//! VR controller aiming for the player's gun and arms in first person
//! (`larp_gpu::vr::aim`): the player's aim object (ped component `0x2c`
//! `+0x1F30`) keeps a frame (rows at `+0x310`, `+0x320`, `+0x330`, its
//! place, packed with its sector, at `+0x340`), copied from the camera by
//! its virtual `+0x28` each update; its origin (virtual `+0x38`, raw
//! `+0x58`) and target (`+0x40`, `+0x48`, raw `+0x60`) are worked out in
//! it, and what points the gun and arms, and keeps the aim in components
//! `0x2c` and `0x13`, asks them.
//!
//! Its class's entries are put in place of ours once one is seen. After
//! the player's object's update its frame is turned and moved onto the
//! controller's ray, so all that is worked out in it follows the
//! controller. The origin and target getters move their answers onto the
//! ray as well, but only while no update has been turned lately (a
//! fallback, should the update not be called for the player); every other
//! object's are its own.
//!
//! The entries are swapped one pointer at a time (an aligned write), so a
//! call made meanwhile goes to one or the other, both whole.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// The aim object's offset in ped component `0x2c`.
const AIM_OBJECT: u64 = 0x1F30;
const AIM_COMPONENT: usize = 0x2c;
/// Its virtual functions' places in its table.
const PUSH: usize = 0x20;
const UPDATE: usize = 0x28;
const ORIGIN: usize = 0x38;
const TARGET: usize = 0x40;
const TARGET_TOO: usize = 0x48;
// The getters are swapped as one run of entries; the update before them.
const _: () = assert!(
    TARGET == ORIGIN + 8 && TARGET_TOO == ORIGIN + 16 && PUSH + 8 == UPDATE && UPDATE < ORIGIN
);
/// The base class's aim (both classes'): its place (packed) at `+0xA0`
/// and an offset from it at `+0xE0` (`0x4EDD300`), the point aimed at
/// (packed) at `+0xF0`, or at `+0x180` while `+0x150` is set
/// (`0x4EDD3E0`). The virtual `+0x20` hands the two on, by name, to what
/// poses the player (the gun and hands).
const PLACE: usize = 0xA0;
const PLACE_OFFSET: usize = 0xE0;
const AIMED_AT: usize = 0xF0;
const OTHER_AIM: usize = 0x150;
/// Its frame: three rows and its place.
const FRAME: usize = 0x310;
/// The class with the frame (its table's RVA); others (a plain one, table
/// `0x61EFE00`, whose update does nothing and whose targets are kept at
/// `+0xB0`) only have their getters' answers moved.
const FRAMED_CLASS: usize = 0x61E_FF00;
static BASE: AtomicUsize = AtomicUsize::new(0);
/// Metres per sector count in a packed place's last lane.
const SECTOR: f32 = 32.0;
/// How far along the title's aim its ray is taken, to turn it.
const REACH: f32 = 100.0;

/// Tables patched, and their entries as they were: `(table, push, update,
/// origin, target, target too)`.
const TABLES: usize = 8;
static PATCHED: [[AtomicUsize; 6]; TABLES] =
    [const { [const { AtomicUsize::new(0) }; 6] }; TABLES];
/// The player's aim object now (0: none).
static PLAYERS: AtomicUsize = AtomicUsize::new(0);
static STARTED: AtomicBool = AtomicBool::new(false);
/// When the player's frame was last turned (ms since `EPOCH`, 0: never),
/// and whose.
static TURNED: AtomicU64 = AtomicU64::new(0);
static TURNED_OBJECT: AtomicUsize = AtomicUsize::new(0);

/// The title's last aim and the controller's ray given for it (from, to;
/// world).
pub(crate) fn last_rays() -> Option<[[f32; 3]; 4]> {
    *LAST.lock().unwrap_or_else(|e| e.into_inner())
}

/// The player's frame when the title's aim was last taken ([`LAST`]).
static LAST_FRAME: std::sync::Mutex<Option<crate::arms::Frame>> = std::sync::Mutex::new(None);

/// The title's level camera and the right controller, in the world: the
/// camera's place and axes (ahead, left, up), the controller's place and
/// axes (ahead, left, up).
pub(crate) struct Hold {
    pub eye: [f32; 3],
    pub camera: [[f32; 3]; 3],
    pub hand: [f32; 3],
    pub controller: [[f32; 3]; 3],
    /// The left controller's place and axes, if tracked.
    pub left: Option<([f32; 3], [[f32; 3]; 3])>,
}

/// The camera and the controller now, if the player's aim was turned lately
/// and the controller's aim is given; none in a vehicle, where the hands
/// and what they hold keep the title's pose (on the wheel, the stick).
pub(crate) fn hold() -> Option<Hold> {
    let at = TURNED.load(Ordering::Acquire);
    if at == 0 || now_ms().saturating_sub(at) > 200 {
        return None;
    }
    if seated() {
        return None;
    }
    let [mut o, mut along, _, _] = last_rays()?;
    // The camera kept with the player since its aim was taken (it may be
    // a frame behind what is placed now: walking, running).
    if let (Some(then), Some(now)) = (*LAST_FRAME.lock().unwrap_or_else(|e| e.into_inner()), crate::arms::player_frame()) {
        o = crate::arms::carry_place(o, &then, &now);
        along = crate::arms::carry_place(along, &then, &now);
    }
    let f = unit(sub(along, o))?;
    let l = unit(cross([0.0, 0.0, 1.0], f))?;
    let u = cross(f, l);
    // The controllers as first read in this frame of the title's (from the
    // camera), for all of it: what is attached to a hand (placed first)
    // and the arms (posed later) from the same reading.
    let mark = frame_mark();
    // The camera last drawn from, carried along with the player since it
    // was first seen (what is attached is placed before this frame's is
    // given).
    let camera = larp_gpu::vr::aim::drawn_camera().map(|c| {
        let now = crate::arms::player_frame();
        let mut seen = DRAWN.lock().unwrap_or_else(|e| e.into_inner());
        match (*seen, now) {
            (Some((was, Some(then))), Some(now)) if was == c => crate::arms::carry_place(c, &then, &now),
            (Some((was, None)), _) if was == c => c,
            _ => {
                *seen = Some((c, now));
                c
            }
        }
    });
    // The title's heading, turned with the player since first seen (it may
    // be a frame behind as the player turns).
    let turn = larp_gpu::vr::aim::title_turn().map(|t| {
        let now = crate::arms::player_frame();
        let yaw = |f: &crate::arms::Frame| f.0[0][1].atan2(f.0[0][0]);
        let mut seen = TURN_SEEN.lock().unwrap_or_else(|e| e.into_inner());
        match (*seen, now) {
            (Some((was, Some(then))), Some(now)) if was.to_bits() == t.to_bits() => t + (yaw(&now) - yaw(&then)),
            (Some((was, None)), _) if was.to_bits() == t.to_bits() => t,
            _ => {
                *seen = Some((t, now));
                t
            }
        }
    })?;
    let (hand, controller) = larp_gpu::vr::aim::hand_at(0, o, camera, mark, turn)?;
    let left = larp_gpu::vr::aim::hand_at(1, o, camera, mark, turn);
    Some(Hold { eye: o, camera: [f, l, u], hand, controller, left })
}

/// The title's heading as first seen, and the player's frame then.
static TURN_SEEN: std::sync::Mutex<Option<(f32, Option<crate::arms::Frame>)>> = std::sync::Mutex::new(None);

/// The camera last drawn from as first seen, and the player's frame then.
static DRAWN: std::sync::Mutex<Option<([f32; 3], Option<crate::arms::Frame>)>> = std::sync::Mutex::new(None);

/// Whether the player is in a vehicle, as the seat was last read (at most
/// 100 ms ago: [`hold`] is asked for every skeleton and attachment drawn).
fn seated() -> bool {
    static READ_AT: AtomicU64 = AtomicU64::new(0);
    static SEATED: AtomicBool = AtomicBool::new(false);
    let now = now_ms();
    if now.saturating_sub(READ_AT.load(Ordering::Relaxed)) > 100 {
        READ_AT.store(now, Ordering::Relaxed);
        SEATED.store(crate::vehicle::seat() != crate::vehicle::Seat::None, Ordering::Relaxed);
    }
    SEATED.load(Ordering::Relaxed)
}

/// The title's aim from `start` to `end` along the right controller instead,
/// in first person with the camera on the player only.
fn ray(start: [f32; 3], end: [f32; 3]) -> Option<([f32; 3], [f32; 3])> {
    if !crate::firstperson::on_player() {
        return None;
    }
    larp_gpu::vr::aim::ray(start, end)
}

/// Which frame of the title's it is: the count its clocks' update keeps,
/// once a frame (title+0x7446270, an `i64`; `larp-game`'s `GameTimer`).
pub(crate) fn frame_mark() -> Option<i64> {
    let base = BASE.load(Ordering::Acquire);
    if base == 0 {
        return None;
    }
    let mut b = Vec::with_capacity(8);
    (crate::vehicle::copy_out((base + 0x744_6270) as u64, 8, &mut b) == 8).then(|| i64::from_le_bytes(b.try_into().unwrap_or([0; 8])))
}

/// The world place of a packed place (its last lane's sector counts).
pub(crate) fn unpack(p: [f32; 4]) -> [f32; 3] {
    unpacked(p)
}

/// After the title works out an attached entity's world matrix (`out`: three
/// rows, then its packed place): in first person, the player's gun (an
/// entity attached within reach in front of the title's camera) carried
/// with the right hand as `arms` posed it (turned as the hand was, kept as
/// far from it); without a posed hand, turned from the camera onto the right
/// controller and put at it. What is worn on a wrist (`arms::worn_on`) is
/// carried with its hand as posed.
pub fn gun_placed(entity: usize, out: *mut [[f32; 4]; 4]) {
    if out.is_null() || !crate::firstperson::on_player() {
        return;
    }
    let Some(hold) = hold() else {
        return;
    };
    let o = hold.eye;
    let [f, l, u] = hold.camera;
    // SAFETY: the title's matrix, just written by its function on this
    // thread.
    let rows = unsafe { out.read_unaligned() };
    let place = unpacked(rows[3]);
    let from_eye = sub(place, o);
    let ahead = dot(from_eye, f);
    if dot(from_eye, from_eye) > GUN_REACH * GUN_REACH {
        return;
    }
    // Only what hangs from the right hand (the gun, on a bone under it).
    // SAFETY: the entity the title passed: its handle.
    let handle = unsafe { ((entity + 0x9c) as *const u32).read_unaligned() };
    let attachment = attachment(handle);
    if !attachment.is_some_and(|a| crate::arms::in_hand(a.1)) {
        if let Some(a) = attachment {
            worn(out, &rows, place, a);
        }
        return;
    }
    larp_gpu::vr::aim::holding();
    // The gun itself (on a bone of its own): its barrel and up as the title
    // holds it, for the hand to be turned so the barrel goes along the
    // controller.
    if attachment.is_some_and(|a| a.2 >= 0) {
        learn_gun(&rows, f, u);
    }
    let moved = crate::arms::hand_moved();
    let (turn, now): (Box<dyn Fn([f32; 3]) -> [f32; 3]>, [f32; 3]) = match moved {
        Some(m) => (
            Box::new(move |v: [f32; 3]| add(add(scale(m.turn[0], v[0]), scale(m.turn[1], v[1])), scale(m.turn[2], v[2]))),
            m.now,
        ),
        None => {
            let [cf, cl, cu] = hold.controller;
            (Box::new(move |v: [f32; 3]| add(add(scale(cf, dot(v, f)), scale(cl, dot(v, l))), scale(cu, dot(v, u)))), hold.hand)
        }
    };
    let mut turned = rows;
    for row in turned.iter_mut().take(3) {
        let r = turn(xyz(*row));
        *row = [r[0], r[1], r[2], row[3]];
    }
    let mut new_place = match moved {
        Some(m) => add(now, turn(sub(place, m.was))),
        None => now,
    };
    // The gun itself, once its barrel is known and the hand posed: set
    // straight from the controller (the barrel along it, its up up, where
    // the hand carries it on average), so the title's sway and bob of the
    // lowered gun, a frame apart from the hand's, do not shake it.
    if moved.is_some()
        && attachment.is_some_and(|a| a.2 >= 0)
        && let Some((b, bs, v, vs)) = *GUN_AXES.lock().unwrap_or_else(|e| e.into_inner())
    {
        let [cf, cl, cu] = hold.controller;
        let mut grip = GUN_GRIP.lock().unwrap_or_else(|e| e.into_inner());
        let off = sub(new_place, hold.hand);
        let sample = [dot(off, cf), dot(off, cl), dot(off, cu)];
        let kept = match *grip {
            Some((e, g)) if e == entity => add(g, scale(sub(sample, g), GRIP_EASE)),
            _ => sample,
        };
        *grip = Some((entity, kept));
        drop(grip);
        // The gun's own axes: barrel, up and the one across, in its rows.
        let mut local = [[0.0f32; 3]; 3];
        local[b][0] = bs;
        local[v][2] = vs;
        let w = 3 - b - v;
        // Across (left) = up x barrel, in the gun's own axes.
        let eb = { let mut e = [0.0; 3]; e[b] = bs; e };
        let ev = { let mut e = [0.0; 3]; e[v] = vs; e };
        let el = cross(ev, eb);
        local[w][1] = el[w];
        for (i, row) in turned.iter_mut().take(3).enumerate() {
            let r = add(add(scale(cf, local[i][0]), scale(cl, local[i][1])), scale(cu, local[i][2]));
            *row = [r[0], r[1], r[2], row[3]];
        }
        new_place = add(hold.hand, add(add(scale(cf, kept[0]), scale(cl, kept[1])), scale(cu, kept[2])));
        let given = [xyz(turned[0]), xyz(turned[1]), xyz(turned[2]), new_place];
        *GUN_GIVEN.lock().unwrap_or_else(|e| e.into_inner()) = Some((now_ms(), given, local, kept));
    }
    turned[3] = packed_like(new_place, rows[3]);
    if !turned.iter().flat_map(|r| r[..3].iter()).all(|c| c.is_finite()) {
        return;
    }
    // SAFETY: as above.
    unsafe { out.write_unaligned(turned) };
    let mut told = GUN_TOLD.lock().unwrap_or_else(|e| e.into_inner());
    // Each gun once.
    let due = !told.contains(&entity) && told.len() < 8;
    if due {
        told.push(entity);
    }
    drop(told);
    if due {
        // SAFETY: the entity the title passed: its type byte.
        let kind = unsafe { ((entity + 0x30) as *const u8).read() };
        let player = crate::vehicle::local_player().and_then(|p| read_u32(p + 0x9c));
        let [cf, cl, cu] = hold.controller;
        let in_hand = |v: [f32; 3]| [dot(v, cf), dot(v, cl), dot(v, cu)];
        tracing::info!(
            entity = format_args!("{entity:#x}"),
            kind,
            with_the_hand = moved.is_some(),
            parent_is_player = attachment.map(|a| Some(a.0) == player),
            parent_bone = attachment.map(|a| a.1),
            own_bone = attachment.map(|a| a.2),
            from_eye = ?[ahead, dot(from_eye, l), dot(from_eye, u)],
            from_controller = ?in_hand(sub(new_place, hold.hand)),
            from_wrist = ?moved.map(|m| in_hand(sub(new_place, m.now))),
            wrist_from_controller = ?moved.map(|m| in_hand(sub(m.now, hold.hand))),
            "aim target: a gun carried (first person; ahead, left, up of the controller)"
        );
    }
}

/// Something attached to `a`'s bone (parent, bone, own bone), at `rows`
/// (`place` in the world): if it is the player's and worn on a wrist,
/// carried with that hand as posed.
fn worn(out: *mut [[f32; 4]; 4], rows: &[[f32; 4]; 4], place: [f32; 3], a: (u32, i16, i16)) {
    // The player's, or by a hand as the title has it (on what draws the
    // player's arms, say).
    let player = crate::vehicle::local_player().and_then(|p| read_u32(p + 0x9c));
    let from_hands = [0, 1].map(|s| crate::arms::moved(s).map(|m| { let d = sub(place, m.was); dot(d, d).sqrt() }));
    if player != Some(a.0) && !from_hands.iter().flatten().any(|&d| d < 0.12) {
        return;
    }
    let side = crate::arms::worn_on(a.1, place);
    let m = side.and_then(crate::arms::moved);
    let mut told = WORN_TOLD.lock().unwrap_or_else(|e| e.into_inner());
    if !told.contains(&(a.1, m.is_some())) && told.len() < 32 {
        told.push((a.1, m.is_some()));
        tracing::info!(
            players = player == Some(a.0),
            bone = a.1,
            own_bone = a.2,
            ?side,
            carried = m.is_some(),
            ?from_hands,
            "aim target: something of the player's attached (worn on a wrist: carried with the hand)"
        );
    }
    drop(told);
    let Some(m) = m else {
        return;
    };
    // Already by the hand as posed (its bone moved, `arms::bone_got`): not
    // again.
    if dot(sub(place, m.now), sub(place, m.now)) < dot(sub(place, m.was), sub(place, m.was)) {
        return;
    }
    let turn = |v: [f32; 3]| add(add(scale(m.turn[0], v[0]), scale(m.turn[1], v[1])), scale(m.turn[2], v[2]));
    let mut turned = *rows;
    for row in turned.iter_mut().take(3) {
        let r = turn(xyz(*row));
        *row = [r[0], r[1], r[2], row[3]];
    }
    turned[3] = packed_like(add(m.now, turn(sub(place, m.was))), rows[3]);
    if !turned.iter().flat_map(|r| r[..3].iter()).all(|c| c.is_finite()) {
        return;
    }
    // SAFETY: the title's matrix, just written by its function on this
    // thread (as in `gun_placed`).
    unsafe { out.write_unaligned(turned) };
}

/// The gun as last placed on the controller: when, its axes and place
/// (world), its axes in the controller's (ahead, left, up), and its place
/// from it.
#[allow(clippy::type_complexity)]
static GUN_GIVEN: std::sync::Mutex<Option<(u64, [[f32; 3]; 4], [[f32; 3]; 3], [f32; 3])>> = std::sync::Mutex::new(None);

/// The gun as last placed (axes and place, world) and as it would be
/// placed now, from the controller as it is now: for it to be put right
/// when drawn (`arms`), the controller and the title's heading having moved
/// on since.
pub(crate) fn gun_given() -> Option<([[f32; 3]; 4], [[f32; 3]; 4])> {
    let (at, given, local, kept) = (*GUN_GIVEN.lock().unwrap_or_else(|e| e.into_inner()))?;
    if now_ms().saturating_sub(at) > 100 {
        return None;
    }
    let hold = hold()?;
    let [cf, cl, cu] = hold.controller;
    let along = |v: [f32; 3]| add(add(scale(cf, v[0]), scale(cl, v[1])), scale(cu, v[2]));
    Some((given, [along(local[0]), along(local[1]), along(local[2]), add(hold.hand, along(kept))]))
}

/// For the log: the bones the player's attachments hang from, told (and
/// whether carried).
static WORN_TOLD: std::sync::Mutex<Vec<(i16, bool)>> = std::sync::Mutex::new(Vec::new());

/// Which of the gun's rows is its barrel and which its up, and their signs:
/// the title's guns' own (the first row the barrel, the third up), unless
/// the title holds a gun steadily another way along the camera.
static GUN_AXES: std::sync::Mutex<Option<(usize, f32, usize, f32)>> =
    std::sync::Mutex::new(Some(GUN_AXES_USUAL));
const GUN_AXES_USUAL: (usize, f32, usize, f32) = (0, 1.0, 2, 1.0);
/// Axes the title holds the gun along the camera by (a row within 18
/// degrees of ahead, another of up: aiming down the sights), and since when
/// (ms): taken once held so for [`GUN_AXES_STEADY`], not from a moment of
/// the gun's being drawn, which may pass by the camera's ahead any way.
static GUN_AXES_SEEN: std::sync::Mutex<Option<((usize, f32, usize, f32), u64)>> = std::sync::Mutex::new(None);
const GUN_AXES_STEADY: u64 = 1000;
/// Where the hand carries the gun from the controller (ahead, left, up),
/// eased over frames, and for which gun.
static GUN_GRIP: std::sync::Mutex<Option<(usize, [f32; 3])>> = std::sync::Mutex::new(None);
/// How much of each frame's grip is taken.
const GRIP_EASE: f32 = 0.03;
/// The gun's barrel and up as the title last held it (world), and when (ms).
static GUN_BASIS: std::sync::Mutex<Option<([f32; 3], [f32; 3], u64)>> = std::sync::Mutex::new(None);


fn learn_gun(rows: &[[f32; 4]; 4], ahead: [f32; 3], up: [f32; 3]) {
    let row = |i: usize| unit(xyz(rows[i]));
    let mut seen = None;
    'rows: for b in 0..3 {
        let Some(rb) = row(b) else { continue };
        let along = dot(rb, ahead);
        if along.abs() < 0.95 {
            continue;
        }
        for v in (0..3).filter(|&v| v != b) {
            let Some(rv) = row(v) else { continue };
            let high = dot(rv, up);
            if high.abs() >= 0.8 {
                seen = Some((b, along.signum(), v, high.signum()));
                break 'rows;
            }
        }
    }
    // The title's lowered hold (a gun carried, not aimed) points its barrel
    // at the ground, which puts the gun's up along the camera's ahead: the
    // rows of a hold down the sights with barrel and up swapped. A
    // candidate that swaps the known axes while their barrel points down is
    // that hold, not another gun's axes.
    let known = *GUN_AXES.lock().unwrap_or_else(|e| e.into_inner());
    if let (Some((b, _, v, _)), Some((kb, ks, kv, _))) = (seen, known)
        && b == kv
        && v == kb
        && row(kb).is_some_and(|r| dot(scale(r, ks), up) < -0.5)
    {
        seen = None;
    }
    let now = now_ms();
    let steady = {
        let mut held = GUN_AXES_SEEN.lock().unwrap_or_else(|e| e.into_inner());
        *held = match (*held, seen) {
            (Some((was, since)), Some(axes)) if was == axes => Some((was, since)),
            (_, Some(axes)) => Some((axes, now)),
            (_, None) => None,
        };
        held.filter(|(_, since)| now.saturating_sub(*since) >= GUN_AXES_STEADY).map(|(a, _)| a)
    };
    let mut axes = GUN_AXES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(steady) = steady
        && *axes != Some(steady)
    {
        *axes = Some(steady);
        let (b, bs, v, vs) = steady;
        tracing::info!(barrel = b, barrel_sign = bs, up = v, up_sign = vs, "aim target: the gun's barrel and up learnt (held along the camera for a second)");
    }
    let Some((b, bs, v, vs)) = *axes else { return };
    drop(axes);
    if let (Some(rb), Some(rv)) = (row(b), row(v)) {
        *GUN_BASIS.lock().unwrap_or_else(|e| e.into_inner()) = Some((scale(rb, bs), scale(rv, vs), now));
    }
}

/// The gun's barrel and up as the title holds it now (world), if learnt and
/// lately seen.
pub(crate) fn gun_basis() -> Option<([f32; 3], [f32; 3])> {
    let (b, u, at) = (*GUN_BASIS.lock().unwrap_or_else(|e| e.into_inner()))?;
    (now_ms().saturating_sub(at) < 200).then_some((b, u))
}

/// An entity's attachment (`handle`): its parent's handle, the parent's
/// bone it is on, its own bone, as the title's attachment record has them
/// (title+0x50ED6C0 finds it).
fn attachment(handle: u32) -> Option<(u32, i16, i16)> {
    let base = BASE.load(Ordering::Acquire);
    if base == 0 {
        return None;
    }
    // SAFETY: the title's lookup of an entity's record by handle (a pure
    // table walk), called on the title's thread.
    let find: extern "system" fn(u32) -> usize = unsafe { std::mem::transmute(base + 0x50E_D6C0) };
    let record = find(handle);
    if record == 0 {
        return None;
    }
    Some((read_u32(record + 0xa0)?, read_u32(record + 0x148)? as u16 as i16, (read_u32(record + 0x148)? >> 16) as u16 as i16))
}

fn read_u32(at: usize) -> Option<u32> {
    let mut b = Vec::with_capacity(4);
    (crate::vehicle::copy_out(at as u64, 4, &mut b) == 4).then(|| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// How far from the title's camera an attached entity may be to be taken
/// for the player's gun (m).
const GUN_REACH: f32 = 1.2;
/// For the log: the guns told.
static GUN_TOLD: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());

/// For the log: the title's last aim and the controller's ray given for
/// it (from, to; world).
static LAST: std::sync::Mutex<Option<[[f32; 3]; 4]>> = std::sync::Mutex::new(None);
static EPOCH: OnceLock<Instant> = OnceLock::new();
/// For the log: frames turned, and when last told.
static TURNS: AtomicU64 = AtomicU64::new(0);
/// For the log: points aimed at moved onto the controller's ray.
static MOVES: AtomicU64 = AtomicU64::new(0);
/// The point last moved: whose, the title's, and what was written.
type Point = Option<(usize, [f32; 4], [f32; 4])>;
static POINT: std::sync::Mutex<Point> = std::sync::Mutex::new(None);

fn same(a: [f32; 4], b: [f32; 4]) -> bool {
    a.iter().zip(&b).all(|(x, y)| x.to_bits() == y.to_bits())
}
static TOLD: AtomicU64 = AtomicU64::new(0);

type Push = extern "system" fn(usize, usize) -> usize;
type Update = extern "system" fn(usize, usize) -> usize;
type Origin = extern "system" fn(usize, *mut [f32; 4], u32) -> usize;
type Target = extern "system" fn(usize, *mut [f32; 4], u32, u8) -> usize;
type TargetToo = extern "system" fn(usize, *mut [f32; 4], u32) -> usize;

/// Starts watching for the player's aim object (the image at `base`).
pub fn start(base: usize) {
    if STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    BASE.store(base, Ordering::Release);
    let _ = EPOCH.set(Instant::now());
    let _ = std::thread::Builder::new()
        .name("larp-aim-target".into())
        .spawn(run);
}

fn now_ms() -> u64 {
    EPOCH.get().map_or(0, |e| e.elapsed().as_millis() as u64 + 1)
}

/// The RVA of `table`, if in the image.
fn rva(table: usize) -> usize {
    table.wrapping_sub(BASE.load(Ordering::Acquire))
}

fn run() {
    let mut class_was = 0usize;
    loop {
        std::thread::sleep(Duration::from_millis(250));
        let object = crate::vehicle::player_components_in_play()
            .and_then(|comps| comps(AIM_COMPONENT))
            // SAFETY: the player's component `0x2c`, larger than the field.
            .map(|c| unsafe { ((c + AIM_OBJECT) as *const u64).read_unaligned() } as usize)
            .filter(|&o| pointer_like(o));
        PLAYERS.store(object.unwrap_or(0), Ordering::Release);
        if let Some(object) = object {
            // SAFETY: the object's first field is its table.
            let table = unsafe { (object as *const usize).read_unaligned() };
            if table != class_was {
                class_was = table;
                tracing::info!(
                    class = format_args!("{:#x}", rva(table)),
                    object = format_args!("{object:#x}"),
                    "VR aim: the player's aim object"
                );
            }
            if pointer_like(table) && !patched(table) {
                // SAFETY: the table of a live object of the title's.
                unsafe { patch(table) };
            }
        }
        let now = now_ms();
        let told = TOLD.load(Ordering::Relaxed);
        if now.saturating_sub(told) >= 10_000 {
            TOLD.store(now, Ordering::Relaxed);
            let turns = TURNS.swap(0, Ordering::Relaxed);
            let moves = MOVES.swap(0, Ordering::Relaxed);
            if turns > 0 || moves > 0 {
                tracing::info!(
                    turns,
                    points_moved = moves,
                    "VR aim: the player's aim frame turned to the right controller (last 10 s)"
                );
            }
        }
    }
}

fn pointer_like(at: usize) -> bool {
    at >= 0x1_0000 && (at >> 47) == 0 && at & 7 == 0
}

fn patched(table: usize) -> bool {
    PATCHED
        .iter()
        .any(|p| p[0].load(Ordering::Acquire) == table)
}

/// The entries `table` had, if patched: push, update, origin, target,
/// target too.
fn originals(table: usize) -> Option<[usize; 5]> {
    PATCHED
        .iter()
        .find(|p| p[0].load(Ordering::Acquire) == table)
        .map(|p| std::array::from_fn(|i| p[i + 1].load(Ordering::Acquire)))
}

/// # Safety
/// `table` is a live object's virtual table, at least `+0x50` long.
unsafe fn patch(table: usize) {
    use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
    let Some(slot) = PATCHED.iter().find(|p| p[0].load(Ordering::Acquire) == 0) else {
        return;
    };
    let push = (table + PUSH) as *mut usize;
    let update = (table + UPDATE) as *mut usize;
    let getters = (table + ORIGIN) as *mut usize;
    let span = TARGET_TOO + 8 - PUSH;
    // SAFETY: the caller's table; its entries read before any is changed,
    // and kept before the table is marked patched.
    unsafe {
        let was = [
            push.read(),
            update.read(),
            getters.read(),
            getters.add(1).read(),
            getters.add(2).read(),
        ];
        if !was.iter().all(|&f| pointer_like(f & !7) && f != 0) {
            return;
        }
        for (i, w) in was.iter().enumerate() {
            slot[i + 1].store(*w, Ordering::Release);
        }
        slot[0].store(table, Ordering::Release);
        let mut old = 0u32;
        if VirtualProtect(push.cast(), span, PAGE_READWRITE, &mut old) == 0 {
            slot[0].store(0, Ordering::Release);
            tracing::warn!("VR aim: the aim object's table couldn't be written");
            return;
        }
        push.write_volatile(pushed as *const () as usize);
        update.write_volatile(updated as *const () as usize);
        getters.write_volatile(origin as *const () as usize);
        getters.add(1).write_volatile(target as *const () as usize);
        getters
            .add(2)
            .write_volatile(target_too as *const () as usize);
        VirtualProtect(push.cast(), span, old, &mut old);
    }
    tracing::info!(
        table = format_args!("{table:#x}"),
        "VR aim: the player's gun and arms follow the right controller"
    );
}

/// The object's table's entries as they were.
fn of(this: usize) -> Option<[usize; 5]> {
    // SAFETY: `this` is an object the title called through this table.
    let table = unsafe { (this as *const usize).read_unaligned() };
    originals(table)
}

fn xyz(v: [f32; 4]) -> [f32; 3] {
    [v[0], v[1], v[2]]
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn add(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn scale(a: [f32; 3], s: f32) -> [f32; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

fn unit(a: [f32; 3]) -> Option<[f32; 3]> {
    let l = dot(a, a).sqrt();
    (l.is_finite() && l > 1e-6).then(|| scale(a, 1.0 / l))
}

/// The turn taking direction `from` to `to` (both unit) without a roll: a
/// turn about up (Z), then one about the level axis across the result.
#[derive(Clone, Copy, Debug)]
struct Turn {
    yaw: (f32, f32),
    axis: [f32; 3],
    pitch: (f32, f32),
}

impl Turn {
    fn between(from: [f32; 3], to: [f32; 3]) -> Turn {
        let yaw = to[1].atan2(to[0]) - from[1].atan2(from[0]);
        let mut turn = Turn {
            yaw: yaw.sin_cos(),
            axis: [0.0; 3],
            pitch: (0.0, 1.0),
        };
        let level = turn.yawed(from);
        let across = cross(level, to);
        if let Some(axis) = unit(across) {
            let angle = dot(across, across).sqrt().atan2(dot(level, to));
            turn.axis = axis;
            turn.pitch = angle.sin_cos();
        }
        turn
    }

    fn yawed(&self, v: [f32; 3]) -> [f32; 3] {
        let (s, c) = self.yaw;
        [c * v[0] - s * v[1], s * v[0] + c * v[1], v[2]]
    }

    /// `v` turned (Rodrigues' formula for the pitch).
    fn apply(&self, v: [f32; 3]) -> [f32; 3] {
        let v = self.yawed(v);
        let (s, c) = self.pitch;
        let k = self.axis;
        add(
            add(scale(v, c), scale(cross(k, v), s)),
            scale(k, dot(k, v) * (1.0 - c)),
        )
    }
}

/// The world place of a packed place: its lanes plus its sector counts
/// (the last lane's two halves) in metres.
fn unpacked(p: [f32; 4]) -> [f32; 3] {
    let bits = p[3].to_bits();
    let (sx, sy) = (bits as u16 as i16, (bits >> 16) as u16 as i16);
    [
        p[0] + f32::from(sx) * SECTOR,
        p[1] + f32::from(sy) * SECTOR,
        p[2],
    ]
}

/// `world` packed in the sector of `like` (its last lane kept).
fn packed_like(world: [f32; 3], like: [f32; 4]) -> [f32; 4] {
    let bits = like[3].to_bits();
    let (sx, sy) = (bits as u16 as i16, (bits >> 16) as u16 as i16);
    [
        world[0] - f32::from(sx) * SECTOR,
        world[1] - f32::from(sy) * SECTOR,
        world[2],
        like[3],
    ]
}

/// The frame `rows` (three rows, then its packed place) turned and moved so
/// the title's aim from `origin` to `target` (world) goes from `from` to
/// `to` instead: each row turned, the place turned about the origin and
/// carried with it.
fn reframed(
    rows: [[f32; 4]; 4],
    origin: [f32; 3],
    target: [f32; 3],
    from: [f32; 3],
    to: [f32; 3],
) -> Option<[[f32; 4]; 4]> {
    let was = unit(sub(target, origin))?;
    let now = unit(sub(to, from))?;
    let turn = Turn::between(was, now);
    let mut out = rows;
    for row in out.iter_mut().take(3) {
        let r = turn.apply(xyz(*row));
        *row = [r[0], r[1], r[2], row[3]];
    }
    let place = add(from, turn.apply(sub(unpacked(rows[3]), origin)));
    out[3] = packed_like(place, rows[3]);
    out.iter()
        .flat_map(|r| r[..3].iter())
        .all(|c| c.is_finite())
        .then_some(out)
}

/// Before the aim object hands its aim on: the player's point aimed at
/// moved onto the controller's ray (as far from the aim's place as it was).
extern "system" fn pushed(this: usize, to: usize) -> usize {
    let Some(f) = of(this) else {
        return 0;
    };
    if this == PLAYERS.load(Ordering::Acquire) {
        move_aimed_at(this);
    }
    // SAFETY: the entry as it was, with this signature.
    let original: Push = unsafe { std::mem::transmute(f[0]) };
    original(this, to)
}

fn move_aimed_at(this: usize) {
    let read = |at: usize| {
        // SAFETY: a 16-byte field of the base class's, inside the object.
        unsafe { ((this + at) as *const [f32; 4]).read_unaligned() }
    };
    // Aimed elsewhere (`+0x180`, a target held): left alone.
    if read(OTHER_AIM).iter().any(|c| c.to_bits() != 0) {
        return;
    }
    let now = read(AIMED_AT);
    // The title's own point: as it left it, or, if it hasn't been set
    // again since it was moved, as it was before.
    let mut kept = POINT.lock().unwrap_or_else(|e| e.into_inner());
    let packed = match *kept {
        Some((at, title, written)) if at == this && same(now, written) => title,
        _ => now,
    };
    let place = read(PLACE);
    if !packed.iter().take(3).chain(place.iter().take(3)).all(|c| c.is_finite())
        || xyz(packed) == [0.0; 3]
    {
        return;
    }
    let point = unpacked(packed);
    // The controller's ray as last given for the camera's own (the frame
    // as the title left it): the point goes on it, as far from its start
    // as the title's was from the camera. The title's point may already be
    // partly turned (found along the turned frame), so it is not turned
    // again by its own heading.
    let last = *LAST.lock().unwrap_or_else(|e| e.into_inner());
    let to = match last {
        Some([camera, _, from, to]) if frame_turned(this) => {
            let Some(dir) = unit(sub(to, from)) else {
                return;
            };
            let reach = dot(sub(point, camera), sub(point, camera)).sqrt();
            add(from, scale(dir, reach))
        }
        _ => {
            let origin = add(unpacked(place), xyz(read(PLACE_OFFSET)));
            let Some((_, to)) = ray(origin, point) else {
                return;
            };
            to
        }
    };
    let moved = packed_like(to, packed);
    *kept = Some((this, packed, moved));
    // SAFETY: as above; the object is the player's, on the thread using it.
    unsafe { ((this + AIMED_AT) as *mut [f32; 4]).write_unaligned(moved) };
    MOVES.fetch_add(1, Ordering::Relaxed);
}

/// After the aim object's update: the player's frame turned onto the
/// controller's ray.
extern "system" fn updated(this: usize, from_camera: usize) -> usize {
    let Some(f) = of(this) else {
        return 0;
    };
    // SAFETY: the entry as it was, with this signature.
    let original: Update = unsafe { std::mem::transmute(f[1]) };
    let r = original(this, from_camera);
    // SAFETY: as in `of`.
    let table = unsafe { (this as *const usize).read_unaligned() };
    if this == PLAYERS.load(Ordering::Acquire) && rva(table) == FRAMED_CLASS {
        turn_frame(this);
    }
    r
}

/// The frame's forward row (the camera's: right, forward, up, place).
const FORWARD: usize = 1;

fn turn_frame(this: usize) {
    let frame = (this + FRAME) as *mut [[f32; 4]; 4];
    // SAFETY: the object's frame, 16-aligned, just written by its update
    // on this thread.
    let rows = unsafe { frame.read_unaligned() };
    // The title's aim: along the frame's forward row, from its place.
    let o = unpacked(rows[3]);
    let Some(dir) = unit(xyz(rows[FORWARD])) else {
        return;
    };
    let along = add(o, scale(dir, REACH));
    let Some((from, to)) = ray(o, along) else {
        return;
    };
    if let Some(turned) = reframed(rows, o, along, from, to) {
        // SAFETY: as above.
        unsafe { frame.write_unaligned(turned) };
        TURNED_OBJECT.store(this, Ordering::Release);
        TURNED.store(now_ms(), Ordering::Release);
        TURNS.fetch_add(1, Ordering::Relaxed);
        *LAST.lock().unwrap_or_else(|e| e.into_inner()) = Some([o, along, from, to]);
        *LAST_FRAME.lock().unwrap_or_else(|e| e.into_inner()) = crate::arms::player_frame();
    }
}

/// Whether `this` frame was turned lately (its getters' answers already
/// follow the controller).
fn frame_turned(this: usize) -> bool {
    let at = TURNED.load(Ordering::Acquire);
    TURNED_OBJECT.load(Ordering::Acquire) == this
        && at != 0
        && now_ms().saturating_sub(at) < 200
}

/// The player's aim origin and target, along the controller: the ones the
/// caller was given, the other asked for.
fn moved(
    this: usize,
    f: [usize; 5],
    origin: Option<[f32; 3]>,
    target: Option<[f32; 3]>,
) -> Option<([f32; 3], [f32; 3])> {
    if this != PLAYERS.load(Ordering::Acquire) || frame_turned(this) {
        return None;
    }
    // SAFETY: the entries as they were, with these signatures.
    let (origin_of, target_of): (Origin, Target) =
        unsafe { (std::mem::transmute(f[2]), std::mem::transmute(f[3])) };
    let o = origin.unwrap_or_else(|| {
        let mut o = [0.0f32; 4];
        origin_of(this, &mut o, 1);
        xyz(o)
    });
    let t = target.unwrap_or_else(|| {
        let mut t = [0.0f32; 4];
        target_of(this, &mut t, 1, 1);
        xyz(t)
    });
    let ray = ray(o, t);
    if let Some((from, to)) = ray {
        *LAST.lock().unwrap_or_else(|e| e.into_inner()) = Some([o, t, from, to]);
        *LAST_FRAME.lock().unwrap_or_else(|e| e.into_inner()) = crate::arms::player_frame();
    }
    ray
}

extern "system" fn origin(this: usize, out: *mut [f32; 4], flag: u32) -> usize {
    let Some(f) = of(this) else {
        return out as usize;
    };
    // SAFETY: as in `moved`.
    let original: Origin = unsafe { std::mem::transmute(f[2]) };
    let r = original(this, out, flag);
    // SAFETY: the caller's vector, just written.
    let given = xyz(unsafe { out.read_unaligned() });
    if let Some((from, _)) = moved(this, f, Some(given), None) {
        // SAFETY: the caller's vector, just written.
        unsafe {
            let w = (*out)[3];
            out.write_unaligned([from[0], from[1], from[2], w]);
        }
    }
    r
}

extern "system" fn target(this: usize, out: *mut [f32; 4], flag: u32, more: u8) -> usize {
    let Some(f) = of(this) else {
        return out as usize;
    };
    // SAFETY: as in `moved`.
    let original: Target = unsafe { std::mem::transmute(f[3]) };
    let r = original(this, out, flag, more);
    // SAFETY: the caller's vector, just written.
    let given = xyz(unsafe { out.read_unaligned() });
    if let Some((_, to)) = moved(this, f, None, Some(given)) {
        // SAFETY: the caller's vector, just written.
        unsafe {
            let w = (*out)[3];
            out.write_unaligned([to[0], to[1], to[2], w]);
        }
    }
    r
}

extern "system" fn target_too(this: usize, out: *mut [f32; 4], flag: u32) -> usize {
    let Some(f) = of(this) else {
        return out as usize;
    };
    // SAFETY: as in `moved`.
    let original: TargetToo = unsafe { std::mem::transmute(f[4]) };
    let r = original(this, out, flag);
    // SAFETY: the caller's vector, just written.
    let given = xyz(unsafe { out.read_unaligned() });
    if let Some((_, to)) = moved(this, f, None, Some(given)) {
        // SAFETY: the caller's vector, just written.
        unsafe {
            let w = (*out)[3];
            out.write_unaligned([to[0], to[1], to[2], w]);
        }
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: [f32; 3], b: [f32; 3]) -> bool {
        a.iter().zip(&b).all(|(x, y)| (x - y).abs() < 1e-4)
    }

    #[test]
    fn a_turn_takes_the_aim_onto_the_new_ray_without_rolling() {
        let was = unit([1.0, 0.2, 0.1]).unwrap();
        let now = unit([-0.3, 0.8, -0.5]).unwrap();
        let turn = Turn::between(was, now);
        assert!(close(turn.apply(was), now));
        // A level right row stays level (no roll).
        let right = unit(cross(was, [0.0, 0.0, 1.0])).unwrap();
        assert!(turn.apply(right)[2].abs() < 1e-4);
        // Straight on: unchanged.
        let still = Turn::between(was, was);
        assert!(close(still.apply([0.3, -0.4, 0.5]), [0.3, -0.4, 0.5]));
    }

    #[test]
    fn a_packed_place_keeps_its_sector() {
        let bits = (3u32 << 16) | (-2i16 as u16 as u32);
        let p = [5.0, 7.0, 40.0, f32::from_bits(bits)];
        assert!(close(unpacked(p), [5.0 - 64.0, 7.0 + 96.0, 40.0]));
        let q = packed_like([1.0, 2.0, 3.0], p);
        assert_eq!(q[3].to_bits(), bits);
        assert!(close(unpacked(q), [1.0, 2.0, 3.0]));
    }

    #[test]
    fn the_frame_follows_the_ray_about_its_origin() {
        // Rows: right, forward (+X), up; placed 2 m behind the origin, in
        // sector (1, 0).
        let sector = f32::from_bits(1);
        let rows = [
            [0.0, -1.0, 0.0, 0.0],
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [8.0, 0.0, 1.0, sector],
        ];
        let origin = [42.0, 0.0, 1.0];
        let target = [142.0, 0.0, 1.0];
        // Turned a quarter left (+Y), started 0.5 m higher.
        let from = [42.0, 0.0, 1.5];
        let to = [42.0, 100.0, 1.5];
        let out = reframed(rows, origin, target, from, to).unwrap();
        assert!(close(xyz(out[1]), [0.0, 1.0, 0.0]));
        assert!(close(xyz(out[0]), [1.0, 0.0, 0.0]));
        assert!(close(xyz(out[2]), [0.0, 0.0, 1.0]));
        // The place was 2 m behind the origin; it still is, along the turn.
        assert!(close(unpacked(out[3]), [42.0, -2.0, 1.5]));
        assert_eq!(out[3][3].to_bits(), 1);
    }
}
