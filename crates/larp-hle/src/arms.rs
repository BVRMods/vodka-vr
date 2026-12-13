//! VR hands in first person (with `LARP_VR_HANDS`, experimental): the
//! player's arms posed onto the controllers where the title draws them.
//!
//! Every skinned thing's bone palette is built each frame from its
//! skeleton's pose (`palette_build`, title+0x4E332B0, and
//! `palette_build_too`, title+0x534D620). The skeleton `S` keeps its pose
//! in a buffer `[S]`: past 0x30 bytes, one 48-byte transform (rotation
//! `x y z w`, place, scale) per bone, each bone's parent-relative first,
//! then from entry `[S+0x1D8]` on its transform in the model's space (x
//! right, y ahead, z up; the origin at the hips), the bone's entry in that
//! second run given by the `i16` table after both (at `[S+0x1D8] * 96`).
//! The skeleton's data `[S+0x18]` has each bone's parent (`i16`, at
//! `[data+0x40]`). The player's ped's matrix (`+0x40`) takes the model's
//! space to the world.
//!
//! Before a palette is built for the player's skeleton (the one whose
//! palette goes to the player's ped's first slot's instance), with first
//! person on and the controllers' aim lately given: each hand (a bone with
//! four or more fingers; the right one's shoulder on the model's +x), with
//! all under it, turned and put at its controller; the forearm and upper
//! arm turned to reach it (two bones, the elbow bent as it was; past the
//! arm's reach, the shoulder carried along). The right hand holding a gun
//! is turned so the gun's barrel goes along the controller; otherwise each
//! hand grips its controller (fingers ahead, thumb up). Afterwards the pose
//! is put back, so nothing else of the title sees it. The gun goes with the
//! hand (`aimtarget::gun_placed`, from [`hand_moved`]).
//!
//! What is worn on a wrist (a watch, bracelets) hangs from bones of its own,
//! not under the arm, which the title keeps at the wrist. Each bone neither
//! under an arm nor holding one (the spine) that stays by one hand as the
//! title poses it ([`NEAR`], nine frames in ten) is taken for worn on that
//! wrist and carried with the hand as posed; so is what is attached to one
//! of them, or attached anywhere and staying by one hand so
//! (`aimtarget::gun_placed`, from [`worn_on`] and [`moved`]), and each bone
//! of another skeleton kept at the player (of other data: what is worn,
//! drawn with a skeleton of its own) that stays by one hand so ([`foreign`]).
//!
//! Any other skeleton of the player's (built from the same data, and kept by
//! the player's ped: its matrix `[S+8]` is the ped's, or one at the ped's
//! place; in first person the title draws the player from more than one) is
//! posed the same way. Other peds share the data, so the data alone is not
//! enough.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// How far behind the controller's aim the wrist is (m).
const GRIP: f32 = 0.07;
/// Fewest bones a skeleton is taken for a ped's with.
const FEWEST: i32 = 200;
const MOST: i32 = 4096;

/// An arm's bones, found from a skeleton's parents.
#[derive(Clone)]
struct Arm {
    upper: usize,
    fore: usize,
    hand: usize,
    /// Under the upper arm, not under the forearm (the upper arm with them).
    upper_only: Vec<usize>,
    /// Under the forearm, not under the hand (the forearm with them).
    fore_only: Vec<usize>,
    /// The hand and all under it.
    hand_all: Vec<usize>,
}

/// Both arms, found from a skeleton's parents.
type Rig = [Arm; 2];

/// The rig found for a skeleton's data (or none there).
static RIG: Mutex<Option<(usize, Option<Rig>)>> = Mutex::new(None);

/// The player's ped's first slot's instance, and when looked up (ms).
static INSTANCE: AtomicUsize = AtomicUsize::new(0);
/// The skeleton whose palette last went to that instance: the player's,
/// every part of whose drawing (the first-person arms among them) is posed.
static SKELETON: AtomicUsize = AtomicUsize::new(0);
static LOOKED: AtomicU64 = AtomicU64::new(0);
static EPOCH: OnceLock<Instant> = OnceLock::new();

fn now_ms() -> u64 {
    EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
}

/// For the gun: the hand's place as the title had it and as posed (world),
/// the turn (the world's axes turned: a vector's turn is the sum of these
/// times its coordinates), and when (ms).
#[derive(Clone, Copy)]
pub(crate) struct Moved {
    pub was: [f32; 3],
    pub now: [f32; 3],
    pub turn: [[f32; 3]; 3],
    pub at: u64,
    /// The player's frame when posed (axes, place: [`player_frame`]).
    frame: Frame,
    /// The hand's controller when posed (place, axes ahead, left, up).
    grip: ([f32; 3], [[f32; 3]; 3]),
}

/// A frame: its axes (x, y, z in the world) and place.
pub(crate) type Frame = ([[f32; 3]; 3], [f32; 3]);

/// The player's frame now (its matrix at `+0x40`: the model's space of its
/// skeletons).
pub(crate) fn player_frame() -> Option<Frame> {
    let p = crate::vehicle::local_player()?;
    let m = read::<[[f32; 4]; 4]>(p + 0x40)?;
    let f = ([[m[0][0], m[0][1], m[0][2]], [m[1][0], m[1][1], m[1][2]], [m[2][0], m[2][1], m[2][2]]], crate::aimtarget::unpack(m[3]));
    f.0.iter().flatten().chain(&f.1).all(|c| c.is_finite()).then_some(f)
}

/// A direction in `from` taken to where it is in `to` (kept as it was to
/// the frame).
pub(crate) fn carry_dir(v: [f32; 3], from: &Frame, to: &Frame) -> [f32; 3] {
    let u = [dot(v, from.0[0]), dot(v, from.0[1]), dot(v, from.0[2])];
    add(add(scale(to.0[0], u[0]), scale(to.0[1], u[1])), scale(to.0[2], u[2]))
}

/// A place, as [`carry_dir`].
pub(crate) fn carry_place(p: [f32; 3], from: &Frame, to: &Frame) -> [f32; 3] {
    add(to.1, carry_dir(sub(p, from.1), from, to))
}

impl Moved {
    /// As posed, carried along with the player since (it walks, turns), and
    /// with the hand's controller since (moved on, a frame or so later).
    fn followed(mut self, side: usize) -> Self {
        if let Some(cur) = player_frame() {
            let from = self.frame;
            let t = self.turn;
            let turn = |v: V| add(add(scale(t[0], v[0]), scale(t[1], v[1])), scale(t[2], v[2]));
            self.was = carry_place(self.was, &from, &cur);
            self.now = carry_place(self.now, &from, &cur);
            // Each world axis: back into the frame then, turned, carried.
            self.turn = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]].map(|e| carry_dir(turn(carry_dir(e, &cur, &from)), &from, &cur));
            self.grip = (carry_place(self.grip.0, &from, &cur), self.grip.1.map(|a| carry_dir(a, &from, &cur)));
            self.frame = cur;
        }
        let now = crate::aimtarget::hold().and_then(|h| if side == 0 { Some((h.hand, h.controller)) } else { h.left });
        if let Some((h1, a1)) = now {
            let (h0, a0) = self.grip;
            // The controller's turn since: into its axes then, out of its
            // axes now.
            let r = |v: V| add(add(scale(a1[0], dot(v, a0[0])), scale(a1[1], dot(v, a0[1]))), scale(a1[2], dot(v, a0[2])));
            let moved = add(h1, r(sub(self.now, h0)));
            if length(sub(moved, self.now)) < 0.5 {
                self.now = moved;
                self.turn = self.turn.map(r);
                self.grip = (h1, a1);
            }
        }
        self
    }
}
/// Per hand: the right, the left.
static MOVED: Mutex<[Option<Moved>; 2]> = Mutex::new([None, None]);

/// How near a hand (its wrist) what is worn on it stays (m).
const NEAR: f32 = 0.12;
/// Bones neither under an arm nor holding one: what may be worn on a wrist
/// (for the skeleton data the rig was found for), each with how near a hand
/// it must stay: [`NEAR`] under the root, [`NEAR_DEEP`] deeper (the hands
/// hang by the hips as the title poses them, where bones of the legs are).
static LOOSE: Mutex<Vec<(usize, f32)>> = Mutex::new(Vec::new());
/// Votes on the bones of other skeletons kept at the player, by their data.
static FOREIGN_VOTES: Mutex<Vec<(usize, Votes)>> = Mutex::new(Vec::new());
/// Whether a skeleton is kept at the player, and when looked (ms).
static OWNED: Mutex<Vec<(usize, bool, u64)>> = Mutex::new(Vec::new());
/// For the log: other skeletons of the player's told (data), and the worn
/// bones told for each.
static FOREIGN_TOLD: Mutex<Vec<(usize, Vec<usize>)>> = Mutex::new(Vec::new());

/// How often a bone (or what is attached to it) was seen, and near each
/// hand (right, left).
#[derive(Clone, Copy)]
struct Vote {
    bone: usize,
    seen: u32,
    near: [u32; 2],
}

/// Votes on what stays by a hand: the loose bones' own places, and things
/// attached to a bone.
struct Votes(Vec<Vote>);

impl Votes {
    fn count(&mut self, bone: usize, near: [bool; 2]) {
        let i = match self.0.iter().position(|v| v.bone == bone) {
            Some(i) => i,
            None if self.0.len() < 1024 => {
                self.0.push(Vote { bone, seen: 0, near: [0, 0] });
                self.0.len() - 1
            }
            None => return,
        };
        let v = &mut self.0[i];
        v.seen += 1;
        for (n, &is) in v.near.iter_mut().zip(&near) {
            *n += u32::from(is);
        }
        // Lately's that count: the older halved.
        if v.seen >= 240 {
            v.seen /= 2;
            v.near = v.near.map(|n| n / 2);
        }
    }

    /// The hand `bone` is worn on: by it nine times in ten, seen 30 times.
    fn side(&self, bone: usize) -> Option<usize> {
        let v = self.0.iter().find(|v| v.bone == bone)?;
        (v.seen >= 30).then(|| (0..2).find(|&s| v.near[s] * 10 >= v.seen * 9)).flatten()
    }
}

static BONE_VOTES: Mutex<Votes> = Mutex::new(Votes(Vec::new()));
/// The bones worn on each hand (right, left), each loose bone with all under
/// it, as last posed.
static WORN: Mutex<[Vec<usize>; 2]> = Mutex::new([Vec::new(), Vec::new()]);
/// How near a hand a bone deeper than the root's own stays to be worn (m).
const NEAR_DEEP: f32 = 0.06;
static ATTACHED_VOTES: Mutex<Votes> = Mutex::new(Votes(Vec::new()));
/// For the log: poses.
static POSED: AtomicU64 = AtomicU64::new(0);
static TOLD: Mutex<Option<Instant>> = Mutex::new(None);

/// The right hand's bones (the hand and all under it) last posed.
static HAND_BONES: Mutex<Vec<usize>> = Mutex::new(Vec::new());
/// The hands' bones (the right, the left) of the player's skeleton.
static HANDS: [AtomicUsize; 2] = [const { AtomicUsize::new(usize::MAX) }; 2];

/// Whether `bone` of the player's skeleton is the right hand's or under it
/// (what hangs from it goes with it).
pub(crate) fn in_hand(bone: i16) -> bool {
    usize::try_from(bone).is_ok_and(|b| HAND_BONES.lock().unwrap_or_else(|e| e.into_inner()).contains(&b))
}

/// The right hand's last move, if lately (100 ms).
pub(crate) fn hand_moved() -> Option<Moved> {
    moved(0)
}

/// A hand's last move (`side` 0 the right, 1 the left), if lately (100 ms).
pub(crate) fn moved(side: usize) -> Option<Moved> {
    let m = MOVED.lock().unwrap_or_else(|e| e.into_inner()).get(side).copied().flatten()?;
    (now_ms().saturating_sub(m.at) < 100).then(|| m.followed(side))
}

/// For something attached to the player's `bone` (not under a hand), now at
/// `place` (world, as the title put it): counted, then the hand it is worn
/// on (0 the right, 1 the left), if any.
pub(crate) fn worn_on(bone: i16, place: [f32; 3]) -> Option<usize> {
    let bone = usize::try_from(bone).ok()?;
    // On a bone worn on a wrist, or under one (only the loose bone heading
    // each is voted on).
    if let Some(side) = WORN.lock().unwrap_or_else(|e| e.into_inner()).iter().position(|w| w.contains(&bone)) {
        return Some(side);
    }
    let mut votes = ATTACHED_VOTES.lock().unwrap_or_else(|e| e.into_inner());
    let near = [0, 1].map(|s| moved(s).is_some_and(|m| length(sub(place, m.was)) < NEAR));
    if moved(0).is_some() || moved(1).is_some() {
        votes.count(bone, near);
    }
    votes.side(bone)
}

fn read<T: Copy>(at: usize) -> Option<T> {
    let mut b = Vec::with_capacity(size_of::<T>());
    if crate::vehicle::copy_out(at as u64, size_of::<T>(), &mut b) != size_of::<T>() {
        return None;
    }
    // SAFETY: `b` holds `size_of::<T>()` bytes; `T` is plain data.
    Some(unsafe { (b.as_ptr() as *const T).read_unaligned() })
}

fn pointer_like(q: usize) -> bool {
    (0x1_0000..0x7fff_ffff_0000).contains(&q)
}

/// The pose put back after the palette is built.
pub struct Saved(Vec<(usize, [u8; 48])>, usize);

/// Skeletons of the player's posed lately (a few), and those being posed
/// now (between [`before`] and [`after`]): [`bone_got`] moves what is worn
/// of the first, not of the second (moved in its pose then).
static PLAYERS: [AtomicUsize; 16] = [const { AtomicUsize::new(0) }; 16];
static PLAYERS_NEXT: AtomicUsize = AtomicUsize::new(0);
static POSING: [AtomicUsize; 16] = [const { AtomicUsize::new(0) }; 16];

/// After the title's `bone_matrix` gave `out` for `skeleton`'s `bone` (its
/// model's space): if the skeleton is the player's and the bone worn on a
/// wrist ([`WORN`]), and it is not being posed now, moved with the hand as
/// posed ([`moved`], through the skeleton's matrix `[S+8]`).
pub fn bone_got(skeleton: usize, bone: i32, out: *mut [[f32; 4]; 4]) {
    if out.is_null() || bone < 0 || skeleton == 0 {
        return;
    }
    if !PLAYERS.iter().any(|p| p.load(Ordering::Relaxed) == skeleton) || POSING.iter().any(|p| p.load(Ordering::Relaxed) == skeleton) {
        return;
    }
    let Some(side) = WORN.lock().unwrap_or_else(|e| e.into_inner()).iter().position(|w| w.contains(&(bone as usize))) else {
        return;
    };
    let Some(m) = moved(side) else { return };
    let Some(matrix) = read::<u64>(skeleton + 8).map(|m| m as usize).filter(|&m| pointer_like(m)) else { return };
    let Some(pm) = read::<[[f32; 4]; 4]>(matrix) else { return };
    let (rx, ry, rz) = ([pm[0][0], pm[0][1], pm[0][2]], [pm[1][0], pm[1][1], pm[1][2]], [pm[2][0], pm[2][1], pm[2][2]]);
    let origin = crate::aimtarget::unpack(pm[3]);
    let to_world_dir = |v: V| add(add(scale(rx, v[0]), scale(ry, v[1])), scale(rz, v[2]));
    let to_model_dir = |v: V| [dot(v, rx), dot(v, ry), dot(v, rz)];
    let turn = |v: V| add(add(scale(m.turn[0], v[0]), scale(m.turn[1], v[1])), scale(m.turn[2], v[2]));
    // SAFETY: the matrix the title's function just wrote, on this thread.
    let rows = unsafe { out.read_unaligned() };
    let mut moved_rows = rows;
    for row in moved_rows.iter_mut().take(3) {
        let r = to_model_dir(turn(to_world_dir([row[0], row[1], row[2]])));
        *row = [r[0], r[1], r[2], row[3]];
    }
    let place = add(to_world_dir([rows[3][0], rows[3][1], rows[3][2]]), origin);
    // The hand as the title has it now in this skeleton (not as when last
    // posed: the arm swings and turns as the player walks).
    let hand = hand_pose(skeleton, HANDS[side].load(Ordering::Relaxed));
    let was = hand.map_or(m.was, |(_, p)| add(to_world_dir(p), origin));
    let now = to_model_dir(sub(add(m.now, turn(sub(place, was))), origin));
    moved_rows[3] = [now[0], now[1], now[2], rows[3][3]];
    let world_of = |r: &[[f32; 4]; 4]| -> [V; 4] {
        [
            to_world_dir([r[0][0], r[0][1], r[0][2]]),
            to_world_dir([r[1][0], r[1][1], r[1][2]]),
            to_world_dir([r[2][0], r[2][1], r[2][2]]),
            add(to_world_dir([r[3][0], r[3][1], r[3][2]]), origin),
        ]
    };
    let frame: Frame = ([rx, ry, rz], origin);
    if let Some(hand) = hand
        && let Some(r) = worn_rows(&rows, &frame, hand, side)
    {
        moved_rows = r;
        *GOT.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(Got { at: now_ms(), side, rows, frame, hand, given: world_of(&moved_rows) });
    }
    if moved_rows.iter().flatten().all(|c| c.is_finite()) {
        // SAFETY: as above.
        unsafe { out.write_unaligned(moved_rows) };
    }
    static TOLD: AtomicU64 = AtomicU64::new(0);
    if TOLD.fetch_add(1, Ordering::Relaxed) < 4 {
        tracing::info!(bone, side, skeleton = format_args!("{skeleton:#x}"), "VR arms: a worn bone asked for, moved with the hand");
    }
}

/// A worn bone's matrix (`rows`: as the title has it, in the model of
/// `frame`) carried from the hand as the title has it (`hand`: turn and
/// place in that model) onto the hand as posed now: turned onto the
/// controller as gripped (as `pose` turns it; the right only without a
/// gun), placed by the posed hand ([`moved`]).
fn worn_rows(rows: &[[f32; 4]; 4], frame: &Frame, (hq, hp): (Q, V), side: usize) -> Option<[[f32; 4]; 4]> {
    let m = moved(side)?;
    let axes = crate::aimtarget::hold().and_then(|h| match side {
        0 if crate::aimtarget::gun_basis().is_none() => Some(h.controller),
        1 => h.left.map(|l| l.1),
        _ => None,
    })?;
    let [rx, ry, rz] = frame.0;
    let to_model_dir = |v: V| [dot(v, rx), dot(v, ry), dot(v, rz)];
    let dq = qnorm(qmul(gripping(axes.map(to_model_dir)), conj(hq)));
    let mut out = *rows;
    for (row, title) in out.iter_mut().zip(rows).take(3) {
        let r = qrot(dq, [title[0], title[1], title[2]]);
        *row = [r[0], r[1], r[2], title[3]];
    }
    let p = add(to_model_dir(sub(m.now, frame.1)), qrot(dq, sub([rows[3][0], rows[3][1], rows[3][2]], hp)));
    out[3] = [p[0], p[1], p[2], rows[3][3]];
    out.iter().flatten().all(|c| c.is_finite()).then_some(out)
}

/// What `bone_got` last gave a worn bone from, and what it gave (axes and
/// place, world): for what is drawn on it to be put right when drawn
/// ([`regive`]: the controllers and the title's heading may have moved on
/// since).
#[derive(Clone, Copy)]
struct Got {
    at: u64,
    side: usize,
    rows: [[f32; 4]; 4],
    frame: Frame,
    hand: (Q, V),
    given: [V; 4],
}
static GOT: Mutex<Option<Got>> = Mutex::new(None);

/// When a skeleton of other data is built that sits where `bone_got` last
/// put a worn bone (what is drawn on it, a watch's face): moved by how far
/// that bone would be put now, as the arms are posed in this frame.
fn regive(skeleton: usize, bones: usize) -> Option<Saved> {
    if bones > 256 {
        return None;
    }
    let matrix = read::<u64>(skeleton + 8).map(|m| m as usize).filter(|&m| pointer_like(m))?;
    let fm = read::<[[f32; 4]; 4]>(matrix)?;
    let fo = crate::aimtarget::unpack(fm[3]);
    // What is drawn on a worn bone, or the gun: as given, and as it would
    // be given now (world).
    let worn = || -> Option<([V; 4], [V; 4], &'static str)> {
        let got = (*GOT.lock().unwrap_or_else(|e| e.into_inner()))?;
        if now_ms().saturating_sub(got.at) > 100 || bones > 16 || length(sub(fo, got.given[3])) > 0.06 {
            return None;
        }
        let new = worn_rows(&got.rows, &got.frame, got.hand, got.side)?;
        let [rx, ry, rz] = got.frame.0;
        let to_world_dir = |v: V| add(add(scale(rx, v[0]), scale(ry, v[1])), scale(rz, v[2]));
        let n = [0, 1, 2].map(|i| to_world_dir([new[i][0], new[i][1], new[i][2]]));
        Some((got.given, [n[0], n[1], n[2], add(to_world_dir([new[3][0], new[3][1], new[3][2]]), got.frame.1)], "worn"))
    };
    let gun = || -> Option<([V; 4], [V; 4], &'static str)> {
        let (given, new) = crate::aimtarget::gun_given()?;
        (length(sub(fo, given[3])) < 0.02).then_some((given, new, "gun"))
    };
    let (given, new, what) = worn().or_else(gun)?;
    let (fx, fy, fz) = ([fm[0][0], fm[0][1], fm[0][2]], [fm[1][0], fm[1][1], fm[1][2]], [fm[2][0], fm[2][1], fm[2][2]]);
    let n = [unit(new[0])?, unit(new[1])?, unit(new[2])?];
    let g = [unit(given[0])?, unit(given[1])?, unit(given[2])?];
    let new_place = new[3];
    // The world's turn from as given to as now: into the given axes, out of
    // the new.
    let turn = |v: V| add(add(scale(n[0], dot(g[0], v)), scale(n[1], dot(g[1], v))), scale(n[2], dot(g[2], v)));
    let shift = sub(new_place, turn(given[3]));
    let moved_by = length(sub(new_place, given[3]));
    let turned_by = (0..3).map(|i| dot(n[i], g[i])).fold(1.0f32, f32::min);
    if moved_by < 0.001 && turned_by > 0.99999 {
        return None;
    }
    let world_turn = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]].map(turn);
    let q_frame = qfrom_columns(fx, fy, fz);
    let by = qnorm(qmul(conj(q_frame), qmul(qfrom_columns(world_turn[0], world_turn[1], world_turn[2]), q_frame)));
    let to_world = |p: V| add(add(add(scale(fx, p[0]), scale(fy, p[1])), scale(fz, p[2])), fo);
    let to_model = |p: V| {
        let d = sub(p, fo);
        [dot(d, fx), dot(d, fy), dot(d, fz)]
    };
    let buffer = read::<u64>(skeleton)? as usize;
    let model = usize::try_from(read::<i32>(skeleton + 0x1d8)?).ok()?;
    if !pointer_like(buffer) || !(bones..MOST as usize).contains(&model) {
        return None;
    }
    let table = buffer + 0x30 + model * 96;
    let mut saved = Vec::new();
    for b in 0..bones {
        let Some(i) = read::<i16>(table + b * 2) else { continue };
        if !(0..model as i16).contains(&i) {
            continue;
        }
        let at = buffer + 0x30 + (model + i as usize) * 48;
        let Some(raw) = read::<[u8; 48]>(at) else { continue };
        let Some(f) = read::<[f32; 7]>(at) else { continue };
        let rot = qnorm(qmul(by, [f[0], f[1], f[2], f[3]]));
        let place = to_model(add(turn(to_world([f[4], f[5], f[6]])), shift));
        if !rot.iter().chain(&place).all(|c| c.is_finite()) {
            continue;
        }
        saved.push((at, raw));
        // SAFETY: an entry of the skeleton's pose buffer's model-space run,
        // on the thread about to build its palette; put back in `after`.
        unsafe {
            (at as *mut [f32; 4]).write_unaligned(rot);
            ((at + 16) as *mut [f32; 3]).write_unaligned(place);
        }
    }
    static TOLD: AtomicU64 = AtomicU64::new(0);
    if !saved.is_empty() && TOLD.fetch_add(1, Ordering::Relaxed) < 12 {
        tracing::info!(
            what,
            skeleton = format_args!("{skeleton:#x}"),
            bones,
            moved_mm = (moved_by * 1000.0).round(),
            turned_deg = turned_by.clamp(-1.0, 1.0).acos().to_degrees().round(),
            "VR arms: what is drawn on a worn bone put right as drawn"
        );
    }
    (!saved.is_empty()).then_some(Saved(saved, 0))
}

/// Before a palette is built for `skeleton` into `out`: the player's arms
/// posed, if they are to be; what to put back.
pub fn before(skeleton: usize, out: usize) -> Option<Saved> {
    let mut saved = posed_for(skeleton, out)?;
    carry_extras(skeleton, &mut saved.0);
    saved.1 = if POSING.iter().any(|p| p.compare_exchange(0, skeleton, Ordering::AcqRel, Ordering::Relaxed).is_ok()) {
        skeleton
    } else {
        0
    };
    if !PLAYERS.iter().any(|p| p.load(Ordering::Relaxed) == skeleton) {
        PLAYERS[PLAYERS_NEXT.fetch_add(1, Ordering::Relaxed) % PLAYERS.len()].store(skeleton, Ordering::Relaxed);
    }
    Some(saved)
}

fn posed_for(skeleton: usize, out: usize) -> Option<Saved> {
    if !crate::firstperson::on_player() {
        return None;
    }
    let now = now_ms();
    if now.saturating_sub(LOOKED.load(Ordering::Relaxed)) > 250 {
        LOOKED.store(now, Ordering::Relaxed);
        let instance = crate::vehicle::local_player()
            .and_then(|p| read::<u64>(p + 0x28))
            .unwrap_or(0) as usize;
        INSTANCE.store(instance, Ordering::Relaxed);
    }
    let instance = INSTANCE.load(Ordering::Relaxed);
    if instance != 0 && (out == instance + 0x268 || out == instance + 0x2a8) {
        SKELETON.store(skeleton, Ordering::Relaxed);
    }
    if skeleton == 0 {
        return None;
    }
    if skeleton != SKELETON.load(Ordering::Relaxed) {
        return other(skeleton);
    }
    pose(skeleton, true)
}

/// A bone's turn and place in its skeleton's model space, from its pose buffer's
/// model-space run.
fn hand_pose(skeleton: usize, bone: usize) -> Option<(Q, V)> {
    let buffer = read::<u64>(skeleton)? as usize;
    let model = usize::try_from(read::<i32>(skeleton + 0x1d8)?).ok()?;
    let total = usize::try_from(read::<i32>(skeleton + 0x1d4)?).ok()?;
    if !pointer_like(buffer) || bone >= total || model >= MOST as usize {
        return None;
    }
    let i = read::<i16>(buffer + 0x30 + model * 96 + bone * 2)?;
    if !(0..model as i16).contains(&i) {
        return None;
    }
    let raw = read::<[f32; 7]>(buffer + 0x30 + (model + i as usize) * 48)?;
    raw.iter().all(|c| c.is_finite()).then_some(([raw[0], raw[1], raw[2], raw[3]], [raw[4], raw[5], raw[6]]))
}

/// The skeleton's bones past its data's (`[S+0x1D0]` to `[S+0x1D4]`, their
/// parents at `[S+0x198]`: what is added to the body, a watch's strap among
/// them) carried along with their parents as posed (each turned and moved
/// as its parent was), those of posed bones first, then of carried ones.
fn carry_extras(skeleton: usize, saved: &mut Vec<(usize, [u8; 48])>) {
    let (Some(buffer), Some(bones), Some(total), Some(model), Some(extra_parents)) = (
        read::<u64>(skeleton).map(|v| v as usize),
        read::<i32>(skeleton + 0x1d0),
        read::<i32>(skeleton + 0x1d4),
        read::<i32>(skeleton + 0x1d8),
        read::<u64>(skeleton + 0x198).map(|v| v as usize),
    ) else {
        return;
    };
    if saved.is_empty() || !(1..MOST).contains(&bones) || total <= bones || total > 4096 || !(total..4096).contains(&model) || !pointer_like(extra_parents) {
        return;
    }
    let (bones, total, model) = (bones as usize, total as usize, model as usize);
    let table = buffer + 0x30 + model * 96;
    let entry = |b: usize| -> Option<usize> {
        let i = read::<i16>(table + b * 2)?;
        (0..model as i16).contains(&i).then(|| buffer + 0x30 + (model + i as usize) * 48)
    };
    let as_floats = |bytes: &[u8; 48]| -> [f32; 12] {
        let mut f = [0f32; 12];
        for (i, c) in bytes.chunks_exact(4).enumerate() {
            f[i] = f32::from_le_bytes([c[0], c[1], c[2], c[3]]);
        }
        f
    };
    let mut carried = 0;
    // Twice: a bone added may hang from one added after it.
    for _ in 0..2 {
        for b in bones..total {
            let Some(p) = read::<i16>(extra_parents + (b - bones) * 2).and_then(|p| usize::try_from(p).ok()) else { continue };
            let (Some(pa), Some(ca)) = (entry(p), entry(b)) else { continue };
            if saved.iter().any(|s| s.0 == ca) {
                continue;
            }
            let Some(was) = saved.iter().find(|s| s.0 == pa).map(|s| as_floats(&s.1)) else { continue };
            let (Some(now), Some(child)) = (read::<[f32; 12]>(pa), read::<[u8; 48]>(ca)) else { continue };
            let c = as_floats(&child);
            let (was_rot, was_place) = ([was[0], was[1], was[2], was[3]], [was[4], was[5], was[6]]);
            let (now_rot, now_place) = ([now[0], now[1], now[2], now[3]], [now[4], now[5], now[6]]);
            let dq = qnorm(qmul(now_rot, conj(was_rot)));
            let rot = qnorm(qmul(dq, [c[0], c[1], c[2], c[3]]));
            let place = add(now_place, qrot(dq, sub([c[4], c[5], c[6]], was_place)));
            if !rot.iter().chain(&place).all(|v| v.is_finite()) {
                continue;
            }
            saved.push((ca, child));
            // SAFETY: an entry of the pose buffer's model-space run (from
            // its table), on the thread about to build from it; put back in
            // `after` from `saved`.
            unsafe {
                (ca as *mut [f32; 4]).write_unaligned(rot);
                ((ca + 16) as *mut [f32; 3]).write_unaligned(place);
            }
            carried += 1;
        }
    }
    static TOLD: AtomicU64 = AtomicU64::new(0);
    if carried > 0 && TOLD.fetch_add(1, Ordering::Relaxed) < 3 {
        tracing::info!(carried, bones, total, skeleton = format_args!("{skeleton:#x}"), "VR arms: bones added to the body carried with their parents");
    }
}

/// A skeleton not the player's: posed as the player's if built from the same
/// data and kept by the player's ped; otherwise, if kept at the player, what
/// is drawn on a worn bone or the gun put right ([`regive`]), or what of it
/// stays by a hand carried with it ([`foreign`]).
fn other(skeleton: usize) -> Option<Saved> {
    // SAFETY: the title's skeleton, passed to the function about to build
    // from it, on this thread.
    let (data, bones) = unsafe {
        let s = skeleton as *const u8;
        ((s.add(0x18) as *const usize).read_unaligned(), (s.add(0x1d0) as *const i32).read_unaligned())
    };
    if !(1..MOST).contains(&bones) || !pointer_like(data) {
        return None;
    }
    let player_data = RIG.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|(d, _)| *d);
    if player_data == Some(data) {
        let is = (FEWEST..MOST).contains(&bones) && owned(skeleton);
        return is.then(|| pose(skeleton, false)).flatten();
    }
    // Another skeleton: only while a hand is posed, and if kept at the
    // player (looked up now and then, there being many).
    if moved(0).is_none() && moved(1).is_none() {
        return None;
    }
    if let Some(s) = regive(skeleton, bones as usize) {
        return Some(s);
    }
    let now = now_ms();
    let mut seen = OWNED.lock().unwrap_or_else(|e| e.into_inner());
    let at = seen.iter().position(|o| o.0 == skeleton);
    let is = match at.map(|i| seen[i]) {
        Some((_, is, when)) if now.saturating_sub(when) < 500 => is,
        _ => {
            let is = owned(skeleton);
            match at {
                Some(i) => seen[i] = (skeleton, is, now),
                None => {
                    if seen.len() >= 4096 {
                        seen.retain(|o| now.saturating_sub(o.2) < 2000);
                    }
                    seen.push((skeleton, is, now));
                }
            }
            is
        }
    };
    drop(seen);
    if is { foreign(skeleton, data, bones as usize) } else { None }
}

/// A skeleton of other data kept at the player (what is worn, drawn with
/// a skeleton of its own): its bones that stay by a hand as the title has
/// them carried with it as posed ([`moved`], in the world: the skeleton's
/// own matrix `[S+8]` takes its model's space there).
fn foreign(skeleton: usize, data: usize, bones: usize) -> Option<Saved> {
    // SAFETY: the title's skeleton, passed to the function about to build
    // from it, on this thread (as in `pose`).
    let (buffer, model) = unsafe {
        let s = skeleton as *const u8;
        ((s as *const usize).read_unaligned(), (s.add(0x1d8) as *const i32).read_unaligned())
    };
    if !pointer_like(buffer) || !(bones as i32..MOST).contains(&model) {
        return None;
    }
    let model = model as usize;
    let table = buffer + 0x30 + model * 96;
    let bone = |b: usize| -> Option<Bone> {
        // SAFETY: as in `pose`: the table has an entry for every bone, the
        // entries of the buffer's model-space run.
        let i = unsafe { ((table + b * 2) as *const i16).read_unaligned() };
        let at = (0..model as i16).contains(&i).then(|| buffer + 0x30 + (model + i as usize) * 48)?;
        let raw = unsafe { (at as *const [f32; 12]).read_unaligned() };
        Some(Bone { at, rot: [raw[0], raw[1], raw[2], raw[3]], place: [raw[4], raw[5], raw[6]] })
    };
    let matrix = read::<u64>(skeleton + 8).map(|m| m as usize).filter(|&m| pointer_like(m))?;
    let m = read::<[[f32; 4]; 4]>(matrix)?;
    let (rx, ry, rz) = ([m[0][0], m[0][1], m[0][2]], [m[1][0], m[1][1], m[1][2]], [m[2][0], m[2][1], m[2][2]]);
    let origin = crate::aimtarget::unpack(m[3]);
    let to_world = |p: V| add(add(add(scale(rx, p[0]), scale(ry, p[1])), scale(rz, p[2])), origin);
    let to_model = |p: V| {
        let d = sub(p, origin);
        [dot(d, rx), dot(d, ry), dot(d, rz)]
    };
    let q_model = qfrom_columns(rx, ry, rz);
    let hands = [moved(0), moved(1)];

    let mut votes = FOREIGN_VOTES.lock().unwrap_or_else(|e| e.into_inner());
    let i = match votes.iter().position(|v| v.0 == data) {
        Some(i) => i,
        None => {
            if votes.len() >= 16 {
                votes.remove(0);
            }
            votes.push((data, Votes(Vec::new())));
            votes.len() - 1
        }
    };
    let mut worn = [Vec::new(), Vec::new()];
    for b in 0..bones.min(512) {
        let Some(bn) = bone(b) else { continue };
        let w = to_world(bn.place);
        votes[i].1.count(b, hands.map(|h| h.is_some_and(|h| length(sub(w, h.was)) < NEAR)));
        if let Some(s) = votes[i].1.side(b) {
            worn[s].push(bn);
        }
    }
    drop(votes);

    let mut told = FOREIGN_TOLD.lock().unwrap_or_else(|e| e.into_inner());
    let names: Vec<usize> = worn.iter().flatten().map(|b| (b.at - buffer - 0x30) / 48 - model).collect();
    match told.iter().position(|t| t.0 == data) {
        Some(i) if told[i].1 == names => {}
        Some(i) => {
            told[i].1.clone_from(&names);
            tracing::info!(data = format_args!("{data:#x}"), bones, worn_right = worn[0].len(), worn_left = worn[1].len(), "VR arms: another skeleton kept at the player, what of it is worn on a wrist");
        }
        None if told.len() < 64 => {
            told.push((data, names));
            tracing::info!(data = format_args!("{data:#x}"), bones, "VR arms: another skeleton kept at the player");
        }
        None => {}
    }
    drop(told);

    let mut saved = Vec::new();
    for (s, list) in worn.iter().enumerate() {
        let Some(h) = hands[s] else { continue };
        let q_turn = qfrom_columns(h.turn[0], h.turn[1], h.turn[2]);
        // The world's turn, in the skeleton's model's space.
        let by = qnorm(qmul(conj(q_model), qmul(q_turn, q_model)));
        let turn = |v: V| add(add(scale(h.turn[0], v[0]), scale(h.turn[1], v[1])), scale(h.turn[2], v[2]));
        for b in list {
            // SAFETY: an entry of the pose buffer's model-space run, on the
            // title's thread during its call.
            let raw = unsafe { (b.at as *const [u8; 48]).read_unaligned() };
            saved.push((b.at, raw));
            let rot = qnorm(qmul(by, b.rot));
            let place = to_model(add(h.now, turn(sub(to_world(b.place), h.was))));
            if rot.iter().chain(&place).all(|c| c.is_finite()) {
                // SAFETY: as above.
                unsafe {
                    (b.at as *mut [f32; 4]).write_unaligned(rot);
                    ((b.at + 16) as *mut [f32; 3]).write_unaligned(place);
                }
            }
        }
    }
    (!saved.is_empty()).then_some(Saved(saved, 0))
}

/// Whether `skeleton`'s matrix (`[S+8]`) is the player's ped's, or one
/// within a metre of the ped's place.
fn owned(skeleton: usize) -> bool {
    let Some(player) = crate::vehicle::local_player() else {
        return false;
    };
    let Some(matrix) = read::<u64>(skeleton + 8).map(|m| m as usize) else {
        return false;
    };
    if matrix == player + 0x40 {
        return true;
    }
    if !pointer_like(matrix) {
        return false;
    }
    let (Some(theirs), Some(ours)) = (read::<[f32; 4]>(matrix + 0x30), read::<[f32; 4]>(player + 0x70)) else {
        return false;
    };
    let d = sub(crate::aimtarget::unpack(theirs), crate::aimtarget::unpack(ours));
    d.iter().all(|c| c.is_finite()) && dot(d, d) < 1.0
}

/// After it: the pose put back.
pub fn after(saved: Option<Saved>) {
    let Some(saved) = saved else { return };
    for &(at, bytes) in &saved.0 {
        // SAFETY: entries of the pose buffer changed in `pose`, on this
        // thread, during the title's call.
        unsafe { (at as *mut [u8; 48]).write_unaligned(bytes) };
    }
    if saved.1 != 0
        && let Some(p) = POSING.iter().find(|p| p.load(Ordering::Relaxed) == saved.1)
    {
        p.store(0, Ordering::Release);
    }
}

fn rig(data: usize, bones: usize) -> Option<Rig> {
    let mut held = RIG.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((d, rig)) = held.as_ref()
        && *d == data
    {
        return rig.clone();
    }
    let rig = find_rig(data, bones);
    tracing::info!(
        data = format_args!("{data:#x}"),
        bones,
        arms = ?rig.as_ref().map(|r| r.clone().map(|a| (a.upper, a.fore, a.hand, a.upper_only.len(), a.fore_only.len(), a.hand_all.len()))),
        "VR arms: the player's skeleton's right arm"
    );
    *held = Some((data, rig.clone()));
    rig
}

fn find_rig(data: usize, bones: usize) -> Option<Rig> {
    let parents_at = read::<u64>(data + 0x40)? as usize;
    let mut b = Vec::with_capacity(bones * 2);
    if crate::vehicle::copy_out(parents_at as u64, bones * 2, &mut b) != bones * 2 {
        return None;
    }
    let parents: Vec<i16> = b.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
    let mut kids = vec![Vec::new(); bones];
    for (i, &p) in parents.iter().enumerate() {
        if p >= 0 && (p as usize) < bones && p as usize != i {
            kids[p as usize].push(i);
        }
    }
    fn depth(kids: &[Vec<usize>], i: usize, left: u32) -> u32 {
        if left == 0 {
            return 0;
        }
        1 + kids[i].iter().map(|&k| depth(kids, k, left - 1)).max().unwrap_or(0)
    }
    fn under(kids: &[Vec<usize>], i: usize, out: &mut Vec<usize>) {
        out.push(i);
        for &k in &kids[i] {
            if out.len() < 4096 {
                under(kids, k, out);
            }
        }
    }
    // Hands: four or more fingers (chains of three or more).
    let hands: Vec<usize> = (0..bones)
        .filter(|&i| kids[i].iter().filter(|&&k| depth(&kids, k, 8) >= 3).count() >= 4)
        .collect();
    if hands.len() != 2 {
        tracing::info!(?hands, "VR arms: not two hands in the player's skeleton");
        return None;
    }
    let arm = |hand: usize| -> Option<Arm> {
        let fore = usize::try_from(parents[hand]).ok()?;
        let upper = usize::try_from(parents[fore]).ok()?;
        let mut hand_all = Vec::new();
        under(&kids, hand, &mut hand_all);
        let mut fore_all = Vec::new();
        under(&kids, fore, &mut fore_all);
        let mut upper_all = Vec::new();
        under(&kids, upper, &mut upper_all);
        let fore_only = fore_all.iter().copied().filter(|i| !hand_all.contains(i)).collect();
        let upper_only = upper_all.iter().copied().filter(|i| !fore_all.contains(i)).collect();
        Some(Arm { upper, fore, hand, upper_only, fore_only, hand_all })
    };
    let rig = [arm(hands[0])?, arm(hands[1])?];
    // Loose bones: neither under an arm nor holding one (the spine, the
    // shoulders, the root).
    let mut taken = vec![false; bones];
    for a in &rig {
        for &i in a.upper_only.iter().chain(&a.fore_only).chain(&a.hand_all) {
            taken[i] = true;
        }
        let mut up = parents[a.upper];
        let mut left = bones;
        while let Ok(p) = usize::try_from(up) {
            if p >= bones || left == 0 {
                break;
            }
            taken[p] = true;
            up = parents[p];
            left -= 1;
        }
    }
    let mut root_kids = vec![false; bones];
    for r in (0..bones).filter(|&i| parents[i] < 0) {
        for &k in &kids[r] {
            let mut all = Vec::new();
            under(&kids, k, &mut all);
            if all.len() <= 16 {
                for i in all {
                    root_kids[i] = true;
                }
            }
        }
    }
    let loose: Vec<(usize, f32)> =
        (0..bones).filter(|&i| !taken[i]).map(|i| (i, if root_kids[i] { NEAR } else { NEAR_DEEP })).collect();
    tracing::info!(loose = loose.len(), "VR arms: bones that may be worn on a wrist");
    *LOOSE.lock().unwrap_or_else(|e| e.into_inner()) = loose;
    *BONE_VOTES.lock().unwrap_or_else(|e| e.into_inner()) = Votes(Vec::new());
    *ATTACHED_VOTES.lock().unwrap_or_else(|e| e.into_inner()) = Votes(Vec::new());
    Some(rig)
}

type V = [f32; 3];
type Q = [f32; 4];

fn sub(a: V, b: V) -> V {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn add(a: V, b: V) -> V {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
fn scale(a: V, s: f32) -> V {
    [a[0] * s, a[1] * s, a[2] * s]
}
fn dot(a: V, b: V) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross(a: V, b: V) -> V {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
fn length(a: V) -> f32 {
    dot(a, a).sqrt()
}
fn unit(a: V) -> Option<V> {
    let n = length(a);
    (n > 1e-6 && n.is_finite()).then(|| scale(a, 1.0 / n))
}

/// Hamilton product `a b` (`b` first, then `a`).
fn qmul(a: Q, b: Q) -> Q {
    let [ax, ay, az, aw] = a;
    let [bx, by, bz, bw] = b;
    [
        aw * bx + ax * bw + ay * bz - az * by,
        aw * by - ax * bz + ay * bw + az * bx,
        aw * bz + ax * by - ay * bx + az * bw,
        aw * bw - ax * bx - ay * by - az * bz,
    ]
}
fn qrot(q: Q, v: V) -> V {
    let u = [q[0], q[1], q[2]];
    let t = scale(cross(u, v), 2.0);
    add(add(v, scale(t, q[3])), cross(u, t))
}
fn qnorm(q: Q) -> Q {
    let n = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt().max(1e-9);
    q.map(|c| c / n)
}
/// The least turn taking direction `a` to `b`.
fn qbetween(a: V, b: V) -> Option<Q> {
    let (a, b) = (unit(a)?, unit(b)?);
    let c = cross(a, b);
    let w = 1.0 + dot(a, b);
    if w < 1e-5 {
        // Opposite: half a turn about any axis across.
        let axis = unit(cross(a, [1.0, 0.0, 0.0])).or_else(|| unit(cross(a, [0.0, 1.0, 0.0])))?;
        return Some([axis[0], axis[1], axis[2], 0.0]);
    }
    Some(qnorm([c[0], c[1], c[2], w]))
}
/// The turn whose matrix has columns `x y z` (orthonormal).
fn qfrom_columns(x: V, y: V, z: V) -> Q {
    let (m00, m11, m22) = (x[0], y[1], z[2]);
    let trace = m00 + m11 + m22;
    let q = if trace > 0.0 {
        let s = (trace + 1.0).sqrt() * 2.0;
        [(y[2] - z[1]) / s, (z[0] - x[2]) / s, (x[1] - y[0]) / s, 0.25 * s]
    } else if m00 > m11 && m00 > m22 {
        let s = (1.0 + m00 - m11 - m22).sqrt() * 2.0;
        [0.25 * s, (y[0] + x[1]) / s, (z[0] + x[2]) / s, (y[2] - z[1]) / s]
    } else if m11 > m22 {
        let s = (1.0 + m11 - m00 - m22).sqrt() * 2.0;
        [(y[0] + x[1]) / s, 0.25 * s, (z[1] + y[2]) / s, (z[0] - x[2]) / s]
    } else {
        let s = (1.0 + m22 - m00 - m11).sqrt() * 2.0;
        [(z[0] + x[2]) / s, (z[1] + y[2]) / s, 0.25 * s, (x[1] - y[0]) / s]
    };
    qnorm(q)
}

/// A bone's transform in the model's space, in the pose buffer.
#[derive(Clone, Copy)]
struct Bone {
    at: usize,
    rot: Q,
    place: V,
}

/// The arms of `skeleton` (the player's, `main`, or another of its data)
/// posed onto the controllers.
fn pose(skeleton: usize, main: bool) -> Option<Saved> {
    // SAFETY (all the reads below of the skeleton and its buffer): the
    // title's skeleton, passed to the function about to build from it, on
    // this thread; checked as pointers and counts first.
    let (buffer, bones, model, data) = unsafe {
        let s = skeleton as *const u8;
        (
            (s as *const usize).read_unaligned(),
            (s.add(0x1d0) as *const i32).read_unaligned(),
            (s.add(0x1d8) as *const i32).read_unaligned(),
            (s.add(0x18) as *const usize).read_unaligned(),
        )
    };
    if !pointer_like(buffer) || !pointer_like(data) || !(FEWEST..MOST).contains(&bones) || !(bones..MOST).contains(&model) {
        return None;
    }
    let rig = rig(data, bones as usize)?;
    let model = model as usize;
    let table = buffer + 0x30 + model * 96;
    let entry = |bone: usize| -> Option<usize> {
        // SAFETY: as above: the table has an entry for every bone.
        let i = unsafe { ((table + bone * 2) as *const i16).read_unaligned() };
        (0..model as i16).contains(&i).then(|| buffer + 0x30 + (model + i as usize) * 48)
    };
    let bone = |b: usize| -> Option<Bone> {
        let at = entry(b)?;
        // SAFETY: an entry of the buffer's model-space run.
        let raw = unsafe { (at as *const [f32; 12]).read_unaligned() };
        Some(Bone { at, rot: [raw[0], raw[1], raw[2], raw[3]], place: [raw[4], raw[5], raw[6]] })
    };
    // The arms by their shoulders' side (+x the right; the gun hangs from a
    // bone under its hand), not by the hands, which cross over to aim.
    let side = |a: &Arm| bone(a.upper).map(|u| u.place[0] > 0.0);
    let right = rig.iter().find(|a| side(a) == Some(true))?.clone();
    let left = rig.iter().find(|a| side(a) == Some(false)).cloned();
    if main {
        HANDS[0].store(right.hand, Ordering::Relaxed);
        HANDS[1].store(left.as_ref().map_or(usize::MAX, |a| a.hand), Ordering::Relaxed);
    }
    if main && *HAND_BONES.lock().unwrap_or_else(|e| e.into_inner()) != right.hand_all {
        *HAND_BONES.lock().unwrap_or_else(|e| e.into_inner()) = right.hand_all.clone();
    }

    let hold = crate::aimtarget::hold()?;
    // What is worn on a wrist: the loose bones by each hand as the title
    // has it (before posing), and those worn on each.
    let loose = LOOSE.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let worn: [Vec<usize>; 2] = {
        let hands = [Some(&right), left.as_ref()].map(|a| a.and_then(|a| bone(a.hand)).map(|b| b.place));
        let mut votes = BONE_VOTES.lock().unwrap_or_else(|e| e.into_inner());
        if main {
            for &(l, near) in &loose {
                if let Some(b) = bone(l) {
                    votes.count(l, hands.map(|h| h.is_some_and(|h| length(sub(b.place, h)) < near)));
                }
            }
        }
        [0, 1].map(|s| loose.iter().map(|l| l.0).filter(|&l| votes.side(l) == Some(s)).collect())
    };
    if main {
        let mut was = WORN.lock().unwrap_or_else(|e| e.into_inner());
        if *was != worn {
            was.clone_from(&worn);
        }
    }
    let player = crate::vehicle::local_player()?;
    let m = read::<[[f32; 4]; 4]>(player + 0x40)?;
    let (rx, ry, rz) = ([m[0][0], m[0][1], m[0][2]], [m[1][0], m[1][1], m[1][2]], [m[2][0], m[2][1], m[2][2]]);
    let origin = crate::aimtarget::unpack(m[3]);
    let to_model_dir = |v: V| [dot(v, rx), dot(v, ry), dot(v, rz)];
    let to_model = |p: V| to_model_dir(sub(p, origin));
    let to_world = |p: V| add(add(add(scale(rx, p[0]), scale(ry, p[1])), scale(rz, p[2])), origin);

    let mut saved = Vec::new();
    // The right hand: turned so the gun's barrel and up (as the title holds
    // it) go along the controller's ahead and up; before the gun is known,
    // as it was to the camera.
    let [cf, cl, cu] = hold.controller.map(to_model_dir);
    let gun = crate::aimtarget::gun_basis().and_then(|(barrel, up)| {
        let b = unit(to_model_dir(barrel))?;
        let l = unit(cross(to_model_dir(up), b))?;
        Some([b, l, cross(b, l)])
    });
    let turn = match gun {
        Some([f, l, u]) => qmul(qfrom_columns(cf, cl, cu), conj(qfrom_columns(f, l, u))),
        None => {
            let hand = bone(right.hand)?;
            qmul(gripping([cf, cl, cu]), conj(hand.rot))
        }
    };
    let wrist = sub(to_model(hold.hand), scale(cf, GRIP));
    let (hand_was, wrist, beyond, reached) = reach(&right, wrist, turn, &bone, &mut saved)?;
    // What is worn is left posed after the palette is built (not put
    // back): the title sets those bones afresh each frame, and what is
    // worn may be drawn from them later than the palette.
    move_bones(&worn[0], hand_was, wrist, turn, &bone, &mut saved);

    let world_turn = |turn: Q| {
        [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]].map(|axis| {
            // The world's axis, in the model's space, turned, back in the
            // world.
            let t = qrot(turn, to_model_dir(axis));
            add(add(scale(rx, t[0]), scale(ry, t[1])), scale(rz, t[2]))
        })
    };
    let at = now_ms();
    if main {
        MOVED.lock().unwrap_or_else(|e| e.into_inner())[0] =
            Some(Moved { was: to_world(hand_was), now: to_world(wrist), turn: world_turn(turn), at, frame: ([rx, ry, rz], origin), grip: (hold.hand, hold.controller) });
    }

    // The left hand: gripping the left controller.
    let left_beyond = left.zip(hold.left).and_then(|(arm, (place, axes))| {
        let [cf, cl, cu] = axes.map(to_model_dir);
        let turn = qmul(gripping([cf, cl, cu]), conj(bone(arm.hand)?.rot));
        let wrist = sub(to_model(place), scale(cf, GRIP));
        let (was, now, beyond, _) = reach(&arm, wrist, turn, &bone, &mut saved)?;
        move_bones(&worn[1], was, now, turn, &bone, &mut saved);
        if main {
            MOVED.lock().unwrap_or_else(|e| e.into_inner())[1] =
                Some(Moved { was: to_world(was), now: to_world(now), turn: world_turn(turn), at, frame: ([rx, ry, rz], origin), grip: (place, axes) });
        }
        Some(beyond)
    });

    if !main {
        return Some(Saved(saved, 0));
    }
    let n = POSED.fetch_add(1, Ordering::Relaxed) + 1;
    let mut told = TOLD.lock().unwrap_or_else(|e| e.into_inner());
    if told.is_none_or(|t| t.elapsed().as_secs() >= 10) {
        *told = Some(Instant::now());
        tracing::info!(
            posed = n,
            beyond,
            reach = reached,
            left_tracked = hold.left.is_some(),
            left_beyond = ?left_beyond,
            worn_right = ?worn[0],
            worn_left = ?worn[1],
            "VR arms: the arms on the controllers"
        );
    }
    Some(Saved(saved, 0))
}

/// A hand's turn gripping a controller whose axes are `ahead, left, up`
/// (model space): the hand's own axes (either hand's: x from the wrist to
/// the fingers, y to the thumb, the fingers curling to -z on the right and
/// +z on the left) with the fingers ahead, the thumb up and the palm facing
/// in (x ahead, y up, z right).
fn gripping([ahead, left, up]: [V; 3]) -> Q {
    qfrom_columns(ahead, up, scale(left, -1.0))
}

/// `arm` posed so its wrist is at `wrist` and its hand turned by `turn`
/// (model space): the hand and all under it turned and moved there, the
/// forearm and upper arm turned to reach it (two bones, the elbow bent as
/// it was; past the arm's reach, the shoulder carried toward the wrist, the
/// title's shoulder not being the player's). What it changes is kept in
/// `saved`. The hand's place as it was, the wrist's now, how far the
/// shoulder was carried, and the reach.
fn reach(
    arm: &Arm,
    wrist: V,
    turn: Q,
    bone: &dyn Fn(usize) -> Option<Bone>,
    saved: &mut Vec<(usize, [u8; 48])>,
) -> Option<(V, V, f32, f32)> {
    let (upper, fore, hand) = (bone(arm.upper)?, bone(arm.fore)?, bone(arm.hand)?);
    let s = upper.place;
    let (a, b) = (length(sub(fore.place, s)), length(sub(hand.place, fore.place)));
    if a < 0.05 || b < 0.05 {
        return None;
    }
    let to = sub(wrist, s);
    let dir = unit(to)?;
    let beyond = (length(to) - (a + b - 1e-3)).max(0.0);
    let s_was = s;
    let s = add(s, scale(dir, beyond));
    let d = length(sub(wrist, s)).clamp((a - b).abs() + 1e-3, a + b - 1e-3);
    let bent = sub(fore.place, s_was);
    let side = unit(sub(bent, scale(dir, dot(bent, dir)))).or_else(|| unit(sub([0.0, 0.0, -1.0], scale(dir, -dir[2]))))?;
    let cos = ((a * a + d * d - b * b) / (2.0 * a * d)).clamp(-1.0, 1.0);
    let sin = (1.0 - cos * cos).sqrt();
    let elbow = add(s, add(scale(dir, a * cos), scale(side, a * sin)));
    let wrist = add(s, scale(dir, d));
    let upper_turn = qbetween(sub(fore.place, s_was), sub(elbow, s))?;
    let fore_turn = qbetween(sub(hand.place, fore.place), sub(wrist, elbow))?;

    // The arm's other bones (twists, helpers) by the segment they lie along
    // as the title has them, whichever bone they hang from: one hung from the
    // upper arm but lying by the wrist goes with the forearm.
    let (mut with_upper, mut with_fore) = (Vec::new(), Vec::new());
    let mut told = Vec::new();
    for (&i, from_upper) in arm.upper_only.iter().map(|i| (i, true)).chain(arm.fore_only.iter().map(|i| (i, false))) {
        let along_fore = if i == arm.upper {
            false
        } else if i == arm.fore {
            true
        } else {
            match bone(i) {
                Some(b) => {
                    let on_fore = from_segment(b.place, fore.place, hand.place) < from_segment(b.place, s_was, fore.place);
                    if length(sub(b.place, hand.place)) < 0.05 {
                        told.push((i, from_upper, on_fore));
                    }
                    on_fore
                }
                None => !from_upper,
            }
        };
        if along_fore { with_fore.push(i) } else { with_upper.push(i) }
    }
    static TOLD_REACH: AtomicU64 = AtomicU64::new(0);
    if !told.is_empty() && TOLD_REACH.fetch_add(1, Ordering::Relaxed) < 2 {
        tracing::info!(hand = arm.hand, ?told, "VR arms: the arm's bones by the wrist (bone, hung from the upper arm, carried with the forearm)");
    }
    move_bones(&with_upper, s_was, s, upper_turn, bone, saved);
    move_bones(&with_fore, fore.place, elbow, fore_turn, bone, saved);
    move_bones(&arm.hand_all, hand.place, wrist, turn, bone, saved);
    Some((hand.place, wrist, beyond, d))
}

/// How far `p` is from the segment from `a` to `b`.
fn from_segment(p: V, a: V, b: V) -> f32 {
    let ab = sub(b, a);
    let t = (dot(sub(p, a), ab) / dot(ab, ab).max(1e-9)).clamp(0.0, 1.0);
    length(sub(p, add(a, scale(ab, t))))
}

/// `bones` turned by `by` about `pivot_was`, which goes to `pivot_now`
/// (model space); what is changed kept in `saved`.
fn move_bones(
    bones: &[usize],
    pivot_was: V,
    pivot_now: V,
    by: Q,
    bone: &dyn Fn(usize) -> Option<Bone>,
    saved: &mut Vec<(usize, [u8; 48])>,
) {
    for &i in bones {
        let Some(b) = bone(i) else { continue };
        // SAFETY: an entry of the pose buffer's model-space run, on the
        // title's thread during its call (as in `pose`).
        let raw = unsafe { (b.at as *const [u8; 48]).read_unaligned() };
        saved.push((b.at, raw));
        let rot = qnorm(qmul(by, b.rot));
        let place = add(pivot_now, qrot(by, sub(b.place, pivot_was)));
        if rot.iter().chain(&place).all(|c| c.is_finite()) {
            // SAFETY: as above.
            unsafe {
                (b.at as *mut [f32; 4]).write_unaligned(rot);
                ((b.at + 16) as *mut [f32; 3]).write_unaligned(place);
            }
        }
    }
}

fn conj(q: Q) -> Q {
    [-q[0], -q[1], -q[2], q[3]]
}
